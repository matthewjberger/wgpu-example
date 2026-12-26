use crate::Scene;
use ash::vk::{self, Handle};
use openxr as xr;
use std::ffi::{CString, c_char, c_void};
use web_time::Instant;

const MULTIVIEW_MASK: Option<std::num::NonZeroU32> = std::num::NonZeroU32::new(0b11);

const VK_TARGET_VERSION: xr::Version = xr::Version::new(1, 1, 0);
const VK_TARGET_VERSION_ASH: u32 = vk::make_api_version(
    0,
    VK_TARGET_VERSION.major() as u32,
    VK_TARGET_VERSION.minor() as u32,
    VK_TARGET_VERSION.patch(),
);

const STORAGE_BINDING_SIZE_ALIGNMENT: u64 = 4;

fn indirect_validation_limits(adapter_limits: &wgpu::Limits) -> wgpu::Limits {
    let largest_offset = u64::from(u32::MAX);
    wgpu::Limits {
        max_buffer_size: adapter_limits.max_buffer_size.min(largest_offset),
        max_uniform_buffer_binding_size: adapter_limits
            .max_uniform_buffer_binding_size
            .min(largest_offset),
        max_storage_buffer_binding_size: adapter_limits
            .max_storage_buffer_binding_size
            .min(largest_offset & !(STORAGE_BINDING_SIZE_ALIGNMENT - 1)),
        ..adapter_limits.clone()
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct MeshUniform {
    mvp: [[[f32; 4]; 4]; 2],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct GridUniform {
    view_proj: [[[f32; 4]; 4]; 2],
    camera_world_pos: [[f32; 4]; 2],
    grid_size: f32,
    grid_min_pixels: f32,
    grid_cell_size: f32,
    orthographic_scale: f32,
    is_orthographic: f32,
    _padding: [f32; 3],
}

#[repr(C)]
#[derive(Copy, Clone, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct SkyUniform {
    proj_inv: [[[f32; 4]; 4]; 2],
    view: [[[f32; 4]; 4]; 2],
}

pub struct XrContext {
    swapchain_buffers: Vec<wgpu::Texture>,
    depth_view: wgpu::TextureView,
    _depth_texture: wgpu::Texture,
    cube_vertex_buffer: wgpu::Buffer,
    cube_index_buffer: wgpu::Buffer,
    green_cube_vertex_buffer: wgpu::Buffer,
    mesh_uniform_buffer: wgpu::Buffer,
    mesh_bind_group: wgpu::BindGroup,
    mesh_pipeline: wgpu::RenderPipeline,
    grid_uniform_buffer: wgpu::Buffer,
    grid_bind_group: wgpu::BindGroup,
    grid_pipeline: wgpu::RenderPipeline,
    sky_uniform_buffer: wgpu::Buffer,
    sky_bind_group: wgpu::BindGroup,
    sky_pipeline: wgpu::RenderPipeline,
    swapchain: xr::Swapchain<xr::Vulkan>,
    stage: xr::Space,
    left_hand_space: xr::Space,
    right_hand_space: xr::Space,
    move_action: xr::Action<xr::Vector2f>,
    left_trigger_action: xr::Action<f32>,
    right_trigger_action: xr::Action<f32>,
    action_set: xr::ActionSet,
    frame_stream: xr::FrameStream<xr::Vulkan>,
    frame_wait: xr::FrameWaiter,
    session: xr::Session<xr::Vulkan>,
    _views: Vec<xr::ViewConfigurationView>,
    _system: xr::SystemId,
    instance: xr::Instance,
    _vk_instance: ash::Instance,
    _vk_entry: ash::Entry,
    resolution: (u32, u32),
    player_position: glam::Vec3,
    session_running: bool,
}

impl XrContext {
    pub fn new() -> Result<(Self, wgpu::Device, wgpu::Queue), Box<dyn std::error::Error>> {
        #[cfg(not(target_os = "android"))]
        let platform_info = ();

        #[cfg(target_os = "android")]
        let platform_info = {
            let android_context = ndk_context::android_context();
            unsafe { xr::AndroidPlatformInfo::new(android_context.vm(), android_context.context()) }
        };

        #[cfg(not(target_os = "android"))]
        let xr_entry = xr::Entry::linked(&platform_info)?;

        #[cfg(target_os = "android")]
        let xr_entry = unsafe { xr::Entry::load(&platform_info)? };

        let mut required_extensions = xr::ExtensionSet::default();
        required_extensions.khr_vulkan_enable2 = true;

        #[cfg(target_os = "android")]
        {
            required_extensions.khr_android_create_instance = true;
        }

        let xr_instance = xr_entry.create_instance(
            &xr::ApplicationInfo {
                application_name: "wgpu-xr-example",
                application_version: 1,
                engine_name: "wgpu",
                engine_version: 1,
                api_version: xr::Version::new(1, 0, 0),
            },
            &required_extensions,
            &[],
            &platform_info,
        )?;

        let system = xr_instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)?;

        let views = xr_instance.enumerate_view_configuration_views(
            system,
            xr::ViewConfigurationType::PRIMARY_STEREO,
        )?;

        let resolution = (
            views[0].recommended_image_rect_width,
            views[0].recommended_image_rect_height,
        );

        let reqs = xr_instance.graphics_requirements::<xr::Vulkan>(system)?;
        if VK_TARGET_VERSION < reqs.min_api_version_supported
            || VK_TARGET_VERSION.major() > reqs.max_api_version_supported.major()
        {
            return Err(format!(
                "OpenXR runtime requires Vulkan version > {}, < {}.0.0",
                reqs.min_api_version_supported,
                reqs.max_api_version_supported.major() + 1
            )
            .into());
        }

        let vk_entry = unsafe { ash::Entry::load()? };
        let flags = wgpu::InstanceFlags::default();
        let instance_exts = <wgpu_hal::vulkan::Api as wgpu_hal::Api>::Instance::desired_extensions(
            &vk_entry,
            VK_TARGET_VERSION_ASH,
            flags,
        )?;

        let vk_instance = unsafe {
            let extensions_cchar: Vec<_> = instance_exts.iter().map(|s| s.as_ptr()).collect();

            let app_name = CString::new("wgpu-xr-example")?;
            let vk_app_info = vk::ApplicationInfo::default()
                .application_name(&app_name)
                .application_version(1)
                .engine_name(&app_name)
                .engine_version(1)
                .api_version(VK_TARGET_VERSION_ASH);

            let vk_instance = xr_instance
                .create_vulkan_instance(
                    system,
                    std::mem::transmute::<
                        unsafe extern "system" fn(
                            vk::Instance,
                            *const c_char,
                        )
                            -> Option<unsafe extern "system" fn()>,
                        unsafe extern "system" fn(
                            *const c_void,
                            *const c_char,
                        )
                            -> Option<unsafe extern "system" fn()>,
                    >(vk_entry.static_fn().get_instance_proc_addr),
                    &vk::InstanceCreateInfo::default()
                        .application_info(&vk_app_info)
                        .enabled_extension_names(&extensions_cchar) as *const _
                        as *const _,
                )?
                .map_err(vk::Result::from_raw)?;

            ash::Instance::load(
                vk_entry.static_fn(),
                vk::Instance::from_raw(vk_instance as _),
            )
        };

        let vk_physical_device = vk::PhysicalDevice::from_raw(unsafe {
            xr_instance.vulkan_graphics_device(system, vk_instance.handle().as_raw() as _)? as _
        });

        let vk_instance_ptr = vk_instance.handle().as_raw() as *const c_void;
        let vk_physical_device_ptr = vk_physical_device.as_raw() as *const c_void;

        let vk_device_properties =
            unsafe { vk_instance.get_physical_device_properties(vk_physical_device) };

        if vk_device_properties.api_version < VK_TARGET_VERSION_ASH {
            return Err("Vulkan physical device doesn't support version 1.1".into());
        }

        let wgpu_vk_instance = unsafe {
            <wgpu_hal::vulkan::Api as wgpu_hal::Api>::Instance::from_raw(
                vk_entry.clone(),
                vk_instance.clone(),
                vk_device_properties.api_version,
                0,
                None,
                instance_exts,
                flags,
                wgpu::MemoryBudgetThresholds::default(),
                false,
                wgpu::VulkanSwapchainKind::Native,
                None,
                None,
            )?
        };

        let wgpu_exposed_adapter = wgpu_vk_instance
            .expose_adapter(vk_physical_device)
            .ok_or("Failed to expose adapter")?;

        let wgpu_features = wgpu_exposed_adapter.features;
        let wgpu_limits = indirect_validation_limits(&wgpu_exposed_adapter.capabilities.limits);
        let enabled_extensions = wgpu_exposed_adapter
            .adapter
            .required_device_extensions(wgpu_features);

        if !wgpu_features.contains(wgpu::Features::MULTIVIEW) {
            return Err("Vulkan physical device doesn't support multiview".into());
        }

        let family_index =
            unsafe { vk_instance.get_physical_device_queue_family_properties(vk_physical_device) }
                .iter()
                .position(|family| family.queue_flags.contains(vk::QueueFlags::GRAPHICS))
                .ok_or("Vulkan physical device has no graphics queue family")?;
        let family_index = u32::try_from(family_index)?;

        let (wgpu_open_device, vk_device_ptr, queue_family_index) = {
            let extensions_cchar: Vec<_> = enabled_extensions.iter().map(|s| s.as_ptr()).collect();
            let mut enabled_phd_features = wgpu_exposed_adapter
                .adapter
                .physical_device_features(&enabled_extensions, wgpu_features);
            let family_info = vk::DeviceQueueCreateInfo::default()
                .queue_family_index(family_index)
                .queue_priorities(&[1.0]);
            let family_infos = [family_info];
            let info = enabled_phd_features
                .add_to_device_create(
                    vk::DeviceCreateInfo::default().queue_create_infos(&family_infos),
                )
                .enabled_extension_names(&extensions_cchar);

            let vk_device = unsafe {
                let vk_device = xr_instance
                    .create_vulkan_device(
                        system,
                        std::mem::transmute::<
                            unsafe extern "system" fn(
                                vk::Instance,
                                *const c_char,
                            )
                                -> Option<unsafe extern "system" fn()>,
                            unsafe extern "system" fn(
                                *const c_void,
                                *const c_char,
                            )
                                -> Option<unsafe extern "system" fn()>,
                        >(vk_entry.static_fn().get_instance_proc_addr),
                        vk_physical_device.as_raw() as _,
                        &info as *const _ as *const _,
                    )?
                    .map_err(vk::Result::from_raw)?;

                ash::Device::load(vk_instance.fp_v1_0(), vk::Device::from_raw(vk_device as _))
            };
            let vk_device_ptr = vk_device.handle().as_raw() as *const c_void;

            let wgpu_open_device = unsafe {
                wgpu_exposed_adapter.adapter.device_from_raw(
                    vk_device,
                    None,
                    &enabled_extensions,
                    wgpu_features,
                    &wgpu_limits,
                    &wgpu::MemoryHints::Performance,
                    family_info.queue_family_index,
                    0,
                )
            }?;

            (
                wgpu_open_device,
                vk_device_ptr,
                family_info.queue_family_index,
            )
        };

        let wgpu_instance =
            unsafe { wgpu::Instance::from_hal::<wgpu_hal::api::Vulkan>(wgpu_vk_instance) };
        let wgpu_adapter = unsafe { wgpu_instance.create_adapter_from_hal(wgpu_exposed_adapter) };
        let (wgpu_device, wgpu_queue) = unsafe {
            wgpu_adapter.create_device_from_hal(
                wgpu_open_device,
                &wgpu::DeviceDescriptor {
                    label: None,
                    required_features: wgpu_features,
                    required_limits: wgpu_limits,
                    memory_hints: wgpu::MemoryHints::Performance,
                    experimental_features: wgpu::ExperimentalFeatures::disabled(),
                    trace: wgpu::Trace::Off,
                    default_queue: wgpu::QueueDescriptor::default(),
                },
            )
        }?;

        let (session, frame_wait, frame_stream) = unsafe {
            xr_instance.create_session::<xr::Vulkan>(
                system,
                &xr::vulkan::SessionCreateInfo {
                    instance: vk_instance_ptr,
                    physical_device: vk_physical_device_ptr,
                    device: vk_device_ptr,
                    queue_family_index,
                    queue_index: 0,
                },
            )
        }?;

        let action_set = xr_instance.create_action_set("gameplay", "Gameplay Actions", 0)?;
        let move_action = action_set.create_action::<xr::Vector2f>("move", "Move", &[])?;

        let left_hand_action =
            action_set.create_action::<xr::Posef>("left_hand_pose", "Left Hand Pose", &[])?;

        let right_hand_action =
            action_set.create_action::<xr::Posef>("right_hand_pose", "Right Hand Pose", &[])?;

        let left_trigger_action =
            action_set.create_action::<f32>("left_trigger", "Left Trigger", &[])?;

        let right_trigger_action =
            action_set.create_action::<f32>("right_trigger", "Right Trigger", &[])?;

        xr_instance.suggest_interaction_profile_bindings(
            xr_instance.string_to_path("/interaction_profiles/oculus/touch_controller")?,
            &[
                xr::Binding::new(
                    &move_action,
                    xr_instance.string_to_path("/user/hand/left/input/thumbstick")?,
                ),
                xr::Binding::new(
                    &left_hand_action,
                    xr_instance.string_to_path("/user/hand/left/input/grip/pose")?,
                ),
                xr::Binding::new(
                    &right_hand_action,
                    xr_instance.string_to_path("/user/hand/right/input/grip/pose")?,
                ),
                xr::Binding::new(
                    &left_trigger_action,
                    xr_instance.string_to_path("/user/hand/left/input/trigger/value")?,
                ),
                xr::Binding::new(
                    &right_trigger_action,
                    xr_instance.string_to_path("/user/hand/right/input/trigger/value")?,
                ),
            ],
        )?;

        session.attach_action_sets(&[&action_set])?;

        let left_hand_space =
            left_hand_action.create_space(&session, xr::Path::NULL, xr::Posef::IDENTITY)?;

        let right_hand_space =
            right_hand_action.create_space(&session, xr::Path::NULL, xr::Posef::IDENTITY)?;

        let stage =
            session.create_reference_space(xr::ReferenceSpaceType::STAGE, xr::Posef::IDENTITY)?;

        let swapchain_format = u32::try_from(vk::Format::R8G8B8A8_SRGB.as_raw())?;
        if !session
            .enumerate_swapchain_formats()?
            .contains(&swapchain_format)
        {
            return Err("OpenXR runtime doesn't support the R8G8B8A8_SRGB swapchain format".into());
        }

        let swapchain = session.create_swapchain(&xr::SwapchainCreateInfo {
            create_flags: xr::SwapchainCreateFlags::EMPTY,
            usage_flags: xr::SwapchainUsageFlags::COLOR_ATTACHMENT
                | xr::SwapchainUsageFlags::SAMPLED,
            format: swapchain_format,
            sample_count: 1,
            width: resolution.0,
            height: resolution.1,
            face_count: 1,
            array_size: 2,
            mip_count: 1,
        })?;

        let swapchain_images = swapchain.enumerate_images()?;
        let swapchain_buffers: Vec<wgpu::Texture> = swapchain_images
            .into_iter()
            .map(|color_image| {
                let color_image = vk::Image::from_raw(color_image);
                let wgpu_hal_texture = unsafe {
                    let hal_dev = wgpu_device
                        .as_hal::<wgpu_hal::vulkan::Api>()
                        .ok_or("Failed to get HAL device")?;
                    hal_dev.texture_from_raw(
                        color_image,
                        &wgpu_hal::TextureDescriptor {
                            label: Some("VR Swapchain"),
                            size: wgpu::Extent3d {
                                width: resolution.0,
                                height: resolution.1,
                                depth_or_array_layers: 2,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8UnormSrgb,
                            usage: wgpu::TextureUses::COLOR_TARGET,
                            memory_flags: wgpu_hal::MemoryFlags::empty(),
                            texture_binding_view_dimension: None,
                            view_formats: vec![],
                        },
                        None,
                        wgpu_hal::vulkan::TextureMemory::External,
                    )
                };
                let texture = unsafe {
                    wgpu_device.create_texture_from_hal::<wgpu_hal::vulkan::Api>(
                        wgpu_hal_texture,
                        &wgpu::TextureDescriptor {
                            label: Some("VR Swapchain"),
                            size: wgpu::Extent3d {
                                width: resolution.0,
                                height: resolution.1,
                                depth_or_array_layers: 2,
                            },
                            mip_level_count: 1,
                            sample_count: 1,
                            dimension: wgpu::TextureDimension::D2,
                            format: wgpu::TextureFormat::Rgba8UnormSrgb,
                            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                            view_formats: &[],
                            texture_binding_view_dimension: None,
                        },
                        wgpu::TextureUses::UNINITIALIZED,
                        false,
                    )
                };
                Ok(texture)
            })
            .collect::<Result<Vec<_>, Box<dyn std::error::Error>>>()?;

        let cube_vertex_buffer = wgpu::util::DeviceExt::create_buffer_init(
            &wgpu_device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("Cube Vertex Buffer"),
                contents: bytemuck::cast_slice(&crate::CUBE_VERTICES),
                usage: wgpu::BufferUsages::VERTEX,
            },
        );

        let cube_index_buffer = wgpu::util::DeviceExt::create_buffer_init(
            &wgpu_device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("Cube Index Buffer"),
                contents: bytemuck::cast_slice(&crate::CUBE_INDICES),
                usage: wgpu::BufferUsages::INDEX,
            },
        );

        let green_cube_vertex_buffer = wgpu::util::DeviceExt::create_buffer_init(
            &wgpu_device,
            &wgpu::util::BufferInitDescriptor {
                label: Some("Green Cube Vertex Buffer"),
                contents: bytemuck::cast_slice(&crate::GREEN_CUBE_VERTICES),
                usage: wgpu::BufferUsages::VERTEX,
            },
        );

        let mesh_uniform_buffer = wgpu_device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Mesh Uniform Buffer"),
            size: std::mem::size_of::<MeshUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let mesh_bind_group_layout =
            wgpu_device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
                label: Some("Mesh Bind Group Layout"),
            });

        let mesh_bind_group = wgpu_device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &mesh_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: mesh_uniform_buffer.as_entire_binding(),
            }],
            label: Some("Mesh Bind Group"),
        });

        let mesh_shader = wgpu_device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("mesh.wesl"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wesl_core::include_wesl!(
                "mesh_multiview"
            ))),
        });

        let mesh_pipeline_layout =
            wgpu_device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Mesh Pipeline Layout"),
                bind_group_layouts: &[Some(&mesh_bind_group_layout)],
                immediate_size: 0,
            });

        let mesh_pipeline = wgpu_device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Mesh Pipeline"),
            layout: Some(&mesh_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &mesh_shader,
                entry_point: Some("vertex_main"),
                buffers: &[Some(crate::Vertex::description(
                    &crate::Vertex::vertex_attributes(),
                ))],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &mesh_shader,
                entry_point: Some("fragment_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Cw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::Less),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: MULTIVIEW_MASK,
            cache: None,
        });

        let grid_uniform_buffer = wgpu_device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Grid Uniform Buffer"),
            size: std::mem::size_of::<GridUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let grid_bind_group_layout =
            wgpu_device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
                label: Some("Grid Bind Group Layout"),
            });

        let grid_bind_group = wgpu_device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &grid_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: grid_uniform_buffer.as_entire_binding(),
            }],
            label: Some("Grid Bind Group"),
        });

        let grid_shader = wgpu_device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("grid.wesl"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wesl_core::include_wesl!(
                "grid"
            ))),
        });

        let grid_pipeline_layout =
            wgpu_device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Grid Pipeline Layout"),
                bind_group_layouts: &[Some(&grid_bind_group_layout)],
                immediate_size: 0,
            });

        let grid_pipeline = wgpu_device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Grid Pipeline"),
            layout: Some(&grid_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &grid_shader,
                entry_point: Some("vertex_main"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &grid_shader,
                entry_point: Some("fragment_main"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::SrcAlpha,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        alpha: wgpu::BlendComponent::OVER,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: wgpu::TextureFormat::Depth32Float,
                depth_write_enabled: Some(false),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState {
                    constant: 2,
                    slope_scale: 2.0,
                    clamp: 0.0,
                },
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: MULTIVIEW_MASK,
            cache: None,
        });

        let sky_uniform_buffer = wgpu_device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Sky Uniform Buffer"),
            size: std::mem::size_of::<SkyUniform>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let sky_bind_group_layout =
            wgpu_device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("Sky Bind Group Layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let sky_bind_group = wgpu_device.create_bind_group(&wgpu::BindGroupDescriptor {
            layout: &sky_bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: sky_uniform_buffer.as_entire_binding(),
            }],
            label: Some("Sky Bind Group"),
        });

        let sky_shader = wgpu_device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("sky.wesl"),
            source: wgpu::ShaderSource::Wgsl(std::borrow::Cow::Borrowed(wesl_core::include_wesl!(
                "sky"
            ))),
        });

        let sky_pipeline_layout =
            wgpu_device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("Sky Pipeline Layout"),
                bind_group_layouts: &[Some(&sky_bind_group_layout)],
                immediate_size: 0,
            });

        let sky_pipeline = wgpu_device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("Sky Pipeline"),
            layout: Some(&sky_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &sky_shader,
                entry_point: Some("vs_sky"),
                buffers: &[],
                compilation_options: Default::default(),
            },
            fragment: Some(wgpu::FragmentState {
                module: &sky_shader,
                entry_point: Some("fs_sky"),
                targets: &[Some(wgpu::ColorTargetState {
                    format: wgpu::TextureFormat::Rgba8UnormSrgb,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
                compilation_options: Default::default(),
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: MULTIVIEW_MASK,
            cache: None,
        });

        let depth_texture = wgpu_device.create_texture(&wgpu::TextureDescriptor {
            label: Some("XR Depth Texture"),
            size: wgpu::Extent3d {
                width: resolution.0,
                height: resolution.1,
                depth_or_array_layers: 2,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth32Float,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
            texture_binding_view_dimension: None,
        });

        let depth_view = depth_texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("XR Depth View"),
            format: Some(wgpu::TextureFormat::Depth32Float),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            aspect: wgpu::TextureAspect::All,
            base_mip_level: 0,
            mip_level_count: None,
            base_array_layer: 0,
            array_layer_count: Some(2),
            usage: None,
            swizzle: wgpu::TextureComponentSwizzle::default(),
        });

        log::info!("OpenXR session created successfully");

        Ok((
            Self {
                _vk_entry: vk_entry,
                _vk_instance: vk_instance,
                instance: xr_instance,
                _system: system,
                session,
                frame_wait,
                frame_stream,
                stage,
                swapchain,
                swapchain_buffers,
                resolution,
                _views: views,
                action_set,
                move_action,
                left_trigger_action,
                right_trigger_action,
                left_hand_space,
                right_hand_space,
                player_position: glam::Vec3::ZERO,
                cube_vertex_buffer,
                cube_index_buffer,
                green_cube_vertex_buffer,
                mesh_uniform_buffer,
                mesh_bind_group,
                mesh_pipeline,
                grid_uniform_buffer,
                grid_bind_group,
                grid_pipeline,
                sky_uniform_buffer,
                sky_bind_group,
                sky_pipeline,
                depth_view,
                _depth_texture: depth_texture,
                session_running: false,
            },
            wgpu_device,
            wgpu_queue,
        ))
    }

    pub fn poll_events(&mut self) -> Result<bool, Box<dyn std::error::Error>> {
        let mut event_buffer = xr::EventDataBuffer::new();
        while let Some(event) = self.instance.poll_event(&mut event_buffer)? {
            match event {
                xr::Event::SessionStateChanged(state_change) => {
                    log::info!("XR Session state changed to: {:?}", state_change.state());
                    match state_change.state() {
                        xr::SessionState::READY => {
                            self.session
                                .begin(xr::ViewConfigurationType::PRIMARY_STEREO)?;
                            self.session_running = true;
                            log::info!("XR Session started");
                        }
                        xr::SessionState::STOPPING => {
                            self.session_running = false;
                            self.session.end()?;
                            log::info!("XR Session ended");
                        }
                        xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                            self.session_running = false;
                            log::info!("XR Session exiting");
                            return Ok(false);
                        }
                        _ => {}
                    }
                }
                xr::Event::InstanceLossPending(_) => {
                    log::info!("XR Instance loss pending");
                    return Ok(false);
                }
                _ => {}
            }
        }
        Ok(true)
    }

    pub fn is_session_running(&self) -> bool {
        self.session_running
    }

    pub fn shutdown(&mut self) {
        if !self.session_running {
            return;
        }

        if let Err(error) = self.session.request_exit() {
            log::warn!("xrRequestExitSession failed during shutdown: {error}");
            self.session_running = false;
            return;
        }

        let mut event_buffer = xr::EventDataBuffer::new();
        for _ in 0..200 {
            match self.instance.poll_event(&mut event_buffer) {
                Ok(Some(xr::Event::SessionStateChanged(state_change))) => {
                    match state_change.state() {
                        xr::SessionState::STOPPING => {
                            if let Err(error) = self.session.end() {
                                log::warn!("xrEndSession failed during shutdown: {error}");
                                break;
                            }
                        }
                        xr::SessionState::EXITING => break,
                        _ => {}
                    }
                }
                Ok(Some(_)) => {}
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(10)),
                Err(error) => {
                    log::warn!("Event polling failed during shutdown: {error}");
                    break;
                }
            }
        }

        self.session_running = false;
    }

    pub fn wait_frame(&mut self) -> Result<xr::FrameState, Box<dyn std::error::Error>> {
        Ok(self.frame_wait.wait()?)
    }

    pub fn update_movement(
        &mut self,
        delta_time: f32,
        predicted_display_time: xr::Time,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.session.sync_actions(&[(&self.action_set).into()])?;

        let move_state = self.move_action.state(&self.session, xr::Path::NULL)?;

        if move_state.current_state.x.abs() > 0.1 || move_state.current_state.y.abs() > 0.1 {
            let (_, views) = self.session.locate_views(
                xr::ViewConfigurationType::PRIMARY_STEREO,
                predicted_display_time,
                &self.stage,
            )?;

            if !views.is_empty() {
                let head_pose = &views[0].pose;
                let head_quat = glam::Quat::from_xyzw(
                    head_pose.orientation.w,
                    head_pose.orientation.z,
                    head_pose.orientation.y,
                    head_pose.orientation.x,
                );
                let head_forward = head_quat * glam::vec3(0.0, 0.0, -1.0);
                let head_yaw = (-head_forward.x).atan2(-head_forward.z);

                let move_speed = 2.0;
                let move_x = move_state.current_state.x;
                let move_z = -move_state.current_state.y;

                let rotated_x = move_x * head_yaw.cos() - move_z * head_yaw.sin();
                let rotated_z = move_x * head_yaw.sin() + move_z * head_yaw.cos();

                self.player_position.x += rotated_x * move_speed * delta_time;
                self.player_position.z += rotated_z * move_speed * delta_time;
            }
        }

        Ok(())
    }

    pub fn render_frame(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &mut Scene,
        _delta_time: f32,
        frame_state: xr::FrameState,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.frame_stream.begin()?;

        if !frame_state.should_render {
            self.frame_stream.end(
                frame_state.predicted_display_time,
                xr::EnvironmentBlendMode::OPAQUE,
                &[],
            )?;
            return Ok(());
        }

        let (view_state_flags, views) = self.session.locate_views(
            xr::ViewConfigurationType::PRIMARY_STEREO,
            frame_state.predicted_display_time,
            &self.stage,
        )?;

        if !view_state_flags
            .contains(xr::ViewStateFlags::POSITION_VALID | xr::ViewStateFlags::ORIENTATION_VALID)
        {
            self.frame_stream.end(
                frame_state.predicted_display_time,
                xr::EnvironmentBlendMode::OPAQUE,
                &[],
            )?;
            return Ok(());
        }

        let image_index = self.swapchain.acquire_image()?;
        self.swapchain.wait_image(xr::Duration::INFINITE)?;

        let swapchain_texture = &self.swapchain_buffers[image_index as usize];
        let resolution = self.resolution;

        let color_view = swapchain_texture.create_view(&wgpu::TextureViewDescriptor {
            label: Some("XR Color View"),
            format: Some(wgpu::TextureFormat::Rgba8UnormSrgb),
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            aspect: wgpu::TextureAspect::All,
            base_mip_level: 0,
            mip_level_count: None,
            base_array_layer: 0,
            array_layer_count: Some(2),
            usage: None,
            swizzle: wgpu::TextureComponentSwizzle::default(),
        });

        let mut view_matrices = [glam::Mat4::IDENTITY; 2];
        let mut projection_matrices = [glam::Mat4::IDENTITY; 2];
        let mut camera_positions = [glam::Vec3::ZERO; 2];

        for (view_index, view) in views.iter().enumerate().take(2) {
            let pose = &view.pose;
            let fov = &view.fov;

            let view_matrix = {
                let rotation = {
                    let o = pose.orientation;
                    let flip_x = glam::Quat::from_axis_angle(glam::Vec3::X, 180.0_f32.to_radians());
                    let openxr_quat = glam::Quat::from_xyzw(o.w, o.z, o.y, o.x);
                    flip_x * openxr_quat
                };

                let translation = glam::vec3(-pose.position.x, pose.position.y, -pose.position.z);

                let eye = translation + self.player_position;
                let target = eye + rotation * glam::Vec3::Z;
                let up = rotation * glam::Vec3::Y;

                glam::camera::rh::view::look_at_mat4(eye, target, up)
            };

            let projection_matrix = {
                let tan_left = fov.angle_left.tan();
                let tan_right = fov.angle_right.tan();
                let tan_up = fov.angle_up.tan();
                let tan_down = fov.angle_down.tan();

                let near = 0.1_f32;
                let far = 1000.0_f32;

                let tan_width = tan_right - tan_left;
                let tan_height = tan_up - tan_down;

                let a11 = 2.0 / tan_width;
                let a22 = 2.0 / tan_height;
                let a31 = (tan_right + tan_left) / tan_width;
                let a32 = (tan_up + tan_down) / tan_height;
                let a33 = -far / (far - near);
                let a43 = -(far * near) / (far - near);

                glam::Mat4::from_cols(
                    glam::vec4(a11, 0.0, 0.0, 0.0),
                    glam::vec4(0.0, a22, 0.0, 0.0),
                    glam::vec4(a31, a32, a33, -1.0),
                    glam::vec4(0.0, 0.0, a43, 0.0),
                )
            };

            let camera_position = {
                let translation = glam::vec3(-pose.position.x, pose.position.y, -pose.position.z);
                translation + self.player_position
            };

            view_matrices[view_index] = view_matrix;
            projection_matrices[view_index] = projection_matrix;
            camera_positions[view_index] = camera_position;
        }

        let sky_uniform = SkyUniform {
            proj_inv: [
                projection_matrices[0].inverse().to_cols_array_2d(),
                projection_matrices[1].inverse().to_cols_array_2d(),
            ],
            view: [
                view_matrices[0].to_cols_array_2d(),
                view_matrices[1].to_cols_array_2d(),
            ],
        };
        queue.write_buffer(
            &self.sky_uniform_buffer,
            0,
            bytemuck::cast_slice(&[sky_uniform]),
        );

        let mut sky_encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Sky Render Encoder"),
        });

        {
            let mut render_pass = sky_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Sky Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: MULTIVIEW_MASK,
            });

            render_pass.set_pipeline(&self.sky_pipeline);
            render_pass.set_bind_group(0, &self.sky_bind_group, &[]);
            render_pass.draw(0..3, 0..1);
        }

        queue.submit(std::iter::once(sky_encoder.finish()));

        let model_translation = glam::Mat4::from_translation(glam::vec3(0.0, 1.5, 2.0));
        let model = model_translation * scene.model;
        let triangle_uniform = MeshUniform {
            mvp: [
                (projection_matrices[0] * view_matrices[0] * model).to_cols_array_2d(),
                (projection_matrices[1] * view_matrices[1] * model).to_cols_array_2d(),
            ],
        };
        queue.write_buffer(
            &self.mesh_uniform_buffer,
            0,
            bytemuck::cast_slice(&[triangle_uniform]),
        );

        let mut triangle_encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Triangle Render Encoder"),
        });

        {
            let mut render_pass = triangle_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Triangle Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: MULTIVIEW_MASK,
            });

            render_pass.set_pipeline(&self.mesh_pipeline);
            render_pass.set_bind_group(0, &self.mesh_bind_group, &[]);
            render_pass.set_vertex_buffer(0, scene.vertex_buffer.slice(..));
            render_pass.set_index_buffer(scene.index_buffer.slice(..), wgpu::IndexFormat::Uint32);
            render_pass.draw_indexed(0..3, 0, 0..1);
        }

        queue.submit(std::iter::once(triangle_encoder.finish()));

        let grid_uniform = GridUniform {
            view_proj: [
                (projection_matrices[0] * view_matrices[0]).to_cols_array_2d(),
                (projection_matrices[1] * view_matrices[1]).to_cols_array_2d(),
            ],
            camera_world_pos: [
                [
                    camera_positions[0].x,
                    camera_positions[0].y,
                    camera_positions[0].z,
                    1.0,
                ],
                [
                    camera_positions[1].x,
                    camera_positions[1].y,
                    camera_positions[1].z,
                    1.0,
                ],
            ],
            grid_size: 100.0,
            grid_min_pixels: 2.0,
            grid_cell_size: 0.025,
            orthographic_scale: 1.0,
            is_orthographic: 0.0,
            _padding: [0.0; 3],
        };
        queue.write_buffer(
            &self.grid_uniform_buffer,
            0,
            bytemuck::cast_slice(&[grid_uniform]),
        );

        let mut grid_encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
            label: Some("Grid Render Encoder"),
        });

        {
            let mut render_pass = grid_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("Grid Render Pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &color_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    depth_slice: None,
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: MULTIVIEW_MASK,
            });

            render_pass.set_pipeline(&self.grid_pipeline);
            render_pass.set_bind_group(0, &self.grid_bind_group, &[]);
            render_pass.draw(0..6, 0..1);
        }

        queue.submit(std::iter::once(grid_encoder.finish()));

        let left_hand_location = self
            .left_hand_space
            .locate(&self.stage, frame_state.predicted_display_time);
        if let Ok(location) = left_hand_location
            && location.location_flags.contains(
                xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID,
            )
        {
            let hand_pose = location.pose;
            let rotation = {
                let o = hand_pose.orientation;
                let flip_x = glam::Quat::from_axis_angle(glam::Vec3::X, 180.0_f32.to_radians());
                let openxr_quat = glam::Quat::from_xyzw(o.w, o.z, o.y, o.x);
                flip_x * openxr_quat
            };
            let translation = glam::vec3(
                -hand_pose.position.x,
                hand_pose.position.y,
                -hand_pose.position.z,
            );
            let hand_world_position = translation + self.player_position;

            let rotation_matrix = glam::Mat4::from_quat(rotation);
            let translation_matrix = glam::Mat4::from_translation(hand_world_position);
            let hand_model = translation_matrix * rotation_matrix;

            let left_hand_uniform = MeshUniform {
                mvp: [
                    (projection_matrices[0] * view_matrices[0] * hand_model).to_cols_array_2d(),
                    (projection_matrices[1] * view_matrices[1] * hand_model).to_cols_array_2d(),
                ],
            };
            queue.write_buffer(
                &self.mesh_uniform_buffer,
                0,
                bytemuck::cast_slice(&[left_hand_uniform]),
            );

            let left_trigger_state = self
                .left_trigger_action
                .state(&self.session, xr::Path::NULL)
                .ok();
            let left_trigger_pulled = left_trigger_state
                .map(|s| s.current_state > 0.5)
                .unwrap_or(false);
            let left_cube_buffer = if left_trigger_pulled {
                &self.green_cube_vertex_buffer
            } else {
                &self.cube_vertex_buffer
            };

            let mut left_hand_encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Left Hand Encoder"),
                });

            {
                let mut render_pass =
                    left_hand_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Left Hand Render Pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &color_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                            depth_slice: None,
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &self.depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: MULTIVIEW_MASK,
                    });

                render_pass.set_pipeline(&self.mesh_pipeline);
                render_pass.set_bind_group(0, &self.mesh_bind_group, &[]);
                render_pass.set_vertex_buffer(0, left_cube_buffer.slice(..));
                render_pass
                    .set_index_buffer(self.cube_index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                render_pass.draw_indexed(0..36, 0, 0..1);
            }

            queue.submit(std::iter::once(left_hand_encoder.finish()));
        }

        let right_hand_location = self
            .right_hand_space
            .locate(&self.stage, frame_state.predicted_display_time);
        if let Ok(location) = right_hand_location
            && location.location_flags.contains(
                xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID,
            )
        {
            let hand_pose = location.pose;
            let rotation = {
                let o = hand_pose.orientation;
                let flip_x = glam::Quat::from_axis_angle(glam::Vec3::X, 180.0_f32.to_radians());
                let openxr_quat = glam::Quat::from_xyzw(o.w, o.z, o.y, o.x);
                flip_x * openxr_quat
            };
            let translation = glam::vec3(
                -hand_pose.position.x,
                hand_pose.position.y,
                -hand_pose.position.z,
            );
            let hand_world_position = translation + self.player_position;

            let rotation_matrix = glam::Mat4::from_quat(rotation);
            let translation_matrix = glam::Mat4::from_translation(hand_world_position);
            let hand_model = translation_matrix * rotation_matrix;

            let right_hand_uniform = MeshUniform {
                mvp: [
                    (projection_matrices[0] * view_matrices[0] * hand_model).to_cols_array_2d(),
                    (projection_matrices[1] * view_matrices[1] * hand_model).to_cols_array_2d(),
                ],
            };
            queue.write_buffer(
                &self.mesh_uniform_buffer,
                0,
                bytemuck::cast_slice(&[right_hand_uniform]),
            );

            let right_trigger_state = self
                .right_trigger_action
                .state(&self.session, xr::Path::NULL)
                .ok();
            let right_trigger_pulled = right_trigger_state
                .map(|s| s.current_state > 0.5)
                .unwrap_or(false);
            let right_cube_buffer = if right_trigger_pulled {
                &self.green_cube_vertex_buffer
            } else {
                &self.cube_vertex_buffer
            };

            let mut right_hand_encoder =
                device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some("Right Hand Encoder"),
                });

            {
                let mut render_pass =
                    right_hand_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: Some("Right Hand Render Pass"),
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view: &color_view,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            },
                            depth_slice: None,
                        })],
                        depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                            view: &self.depth_view,
                            depth_ops: Some(wgpu::Operations {
                                load: wgpu::LoadOp::Load,
                                store: wgpu::StoreOp::Store,
                            }),
                            stencil_ops: None,
                        }),
                        timestamp_writes: None,
                        occlusion_query_set: None,
                        multiview_mask: MULTIVIEW_MASK,
                    });

                render_pass.set_pipeline(&self.mesh_pipeline);
                render_pass.set_bind_group(0, &self.mesh_bind_group, &[]);
                render_pass.set_vertex_buffer(0, right_cube_buffer.slice(..));
                render_pass
                    .set_index_buffer(self.cube_index_buffer.slice(..), wgpu::IndexFormat::Uint32);
                render_pass.draw_indexed(0..36, 0, 0..1);
            }

            queue.submit(std::iter::once(right_hand_encoder.finish()));
        }

        self.swapchain.release_image()?;

        let rect = xr::Rect2Di {
            offset: xr::Offset2Di { x: 0, y: 0 },
            extent: xr::Extent2Di {
                width: resolution.0 as i32,
                height: resolution.1 as i32,
            },
        };

        let sub_images: Vec<_> = views
            .iter()
            .enumerate()
            .map(|(view_index, view)| {
                xr::CompositionLayerProjectionView::new()
                    .pose(view.pose)
                    .fov(view.fov)
                    .sub_image(
                        xr::SwapchainSubImage::new()
                            .swapchain(&self.swapchain)
                            .image_array_index(view_index as u32)
                            .image_rect(rect),
                    )
            })
            .collect();

        let projection_layer = xr::CompositionLayerProjection::new()
            .space(&self.stage)
            .views(&sub_images);

        self.frame_stream.end(
            frame_state.predicted_display_time,
            xr::EnvironmentBlendMode::OPAQUE,
            &[&projection_layer],
        )?;

        Ok(())
    }
}

pub fn run_xr() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(not(target_os = "android"))]
    env_logger::init();
    log::info!("Initializing OpenXR mode");

    let (mut xr_context, device, queue) = XrContext::new()?;
    let mut scene = Scene::new(&device, wgpu::TextureFormat::Rgba8UnormSrgb);
    let mut last_render_time = Instant::now();

    log::info!("Starting XR render loop");

    loop {
        match xr_context.poll_events() {
            Ok(true) => {}
            Ok(false) => {
                log::info!("XR session ended, exiting");
                break;
            }
            Err(error) => {
                log::warn!("XR event polling failed, shutting down: {error}");
                break;
            }
        }

        if !xr_context.is_session_running() {
            std::thread::sleep(std::time::Duration::from_millis(10));
            continue;
        }

        let now = Instant::now();
        let delta_time = (now - last_render_time).as_secs_f32();
        last_render_time = now;

        scene.model *= glam::Mat4::from_axis_angle(glam::Vec3::Y, 30_f32.to_radians() * delta_time);

        let frame_state = match xr_context.wait_frame() {
            Ok(frame_state) => frame_state,
            Err(error) => {
                log::warn!("xrWaitFrame failed, shutting down: {error}");
                break;
            }
        };

        if let Err(error) =
            xr_context.update_movement(delta_time, frame_state.predicted_display_time)
        {
            log::warn!("Action sync failed, shutting down: {error}");
            break;
        }

        if let Err(error) =
            xr_context.render_frame(&device, &queue, &mut scene, delta_time, frame_state)
        {
            log::warn!("Frame rendering failed, shutting down: {error}");
            break;
        }
    }

    log::info!("Draining GPU work before teardown");
    let _ = device.poll(wgpu::PollType::Wait {
        submission_index: None,
        timeout: None,
    });
    xr_context.shutdown();
    drop(xr_context);

    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "openxr")]
    {
        app_core::run_xr()
    }

    #[cfg(not(feature = "openxr"))]
    {
        let event_loop = winit::event_loop::EventLoop::builder().build()?;
        event_loop.set_control_flow(winit::event_loop::ControlFlow::Poll);
        event_loop.run_app(Box::new(app_core::App::default()))?;
        Ok(())
    }
}

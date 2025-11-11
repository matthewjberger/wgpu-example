use clap::Parser;

#[derive(Parser)]
#[command(author, version, about, long_about = None)]
struct Args {
    #[cfg(feature = "openxr")]
    #[arg(long)]
    openxr: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "openxr")]
    {
        let args = Args::parse();
        if args.openxr {
            app_core::run_xr()?;
            return Ok(());
        }
    }

    let event_loop = winit::event_loop::EventLoop::builder().build()?;
    event_loop.set_control_flow(winit::event_loop::ControlFlow::Poll);
    let mut app = app_core::App::default();
    event_loop.run_app(&mut app)?;
    Ok(())
}

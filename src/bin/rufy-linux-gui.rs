use clap::Parser;
use rufy_linux::cli::{BusKind, GuiCli};
use rufy_linux::gui::{self, backend::GuiBus};

fn main() -> iced::Result {
    let cli = GuiCli::parse();
    if cli.software_render {
        // SAFETY: Called once at process startup before iced/tokio spawns any worker threads.
        unsafe {
            std::env::set_var("ICED_BACKEND", "tiny-skia");
        }
    }
    let bus = match cli.bus {
        BusKind::System => GuiBus::System,
        BusKind::Session => GuiBus::Session,
    };
    gui::run(bus, cli.allow_loop, cli.image)
}

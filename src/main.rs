mod app;
mod editor;
mod json;
mod search;

use eframe::egui;

fn main() -> eframe::Result {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([1160.0, 730.0])
            .with_min_inner_size([780.0, 500.0]),
        ..Default::default()
    };
    eframe::run_native(
        "xUtils",
        options,
        Box::new(|context| {
            #[cfg(target_os = "macos")]
            install_macos_fonts(&context.egui_ctx);
            Ok(Box::new(app::JsonApp::new(&context.egui_ctx)))
        }),
    )
}

#[cfg(target_os = "macos")]
fn install_macos_fonts(ctx: &egui::Context) {
    // 从 macOS 本机读取界面字体和等宽字体，缺失字符继续走系统字体回退。
    let mut fonts = egui::FontDefinitions::default();
    for (name, path, family) in [
        (
            "SF Pro",
            "/System/Library/Fonts/SFNS.ttf",
            egui::FontFamily::Proportional,
        ),
        (
            "Menlo",
            "/System/Library/Fonts/Menlo.ttc",
            egui::FontFamily::Monospace,
        ),
    ] {
        if let Ok(bytes) = std::fs::read(path) {
            fonts
                .font_data
                .insert(name.into(), egui::FontData::from_owned(bytes).into());
            fonts
                .families
                .entry(family)
                .or_default()
                .insert(0, name.into());
        }
    }
    ctx.set_fonts(fonts);
}

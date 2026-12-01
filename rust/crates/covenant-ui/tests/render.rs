//! Off-screen rendering tests.
//!
//! Slint ships a software renderer that draws into a memory buffer, which
//! makes the "pixel fidelity" requirement testable on a machine with no
//! display and no GPU (CI, containers). These assertions are the safety net of
//! the design-system port: they fail if the bar stops being 750 px wide, if the
//! window stops being transparent around it, or if the palette is not applied.
//!
//! Everything runs on one thread because a Slint platform is process-global and
//! window creation must happen on the thread that installed it.

use std::rc::Rc;

use covenant_ui::{apply_theme, result_model, result_row, MainWindow};
use slint::platform::software_renderer::{
    MinimalSoftwareWindow, PremultipliedRgbaColor, RepaintBufferType,
};
use slint::platform::WindowAdapter;
use slint::PhysicalSize;

const WIDTH: u32 = 800;
const HEIGHT: u32 = 520;

struct SoftPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl slint::platform::Platform for SoftPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

fn install_platform() -> Rc<MinimalSoftwareWindow> {
    let window = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(SoftPlatform {
        window: window.clone(),
    }))
    .expect("no other platform installed in this test binary");
    window.set_size(PhysicalSize::new(WIDTH, HEIGHT));
    window
}

fn render(
    window: &Rc<MinimalSoftwareWindow>,
    theme_gradient: Option<&str>,
    rows: Vec<covenant_ui::ResultRow>,
) -> Vec<PremultipliedRgbaColor> {
    let ui = MainWindow::new().expect("main window");
    apply_theme(&ui, theme_gradient, 0.0);
    ui.set_results(result_model(rows));
    ui.show().expect("show");

    let mut buffer = vec![PremultipliedRgbaColor::default(); (WIDTH * HEIGHT) as usize];
    window.request_redraw();
    let drew = window.draw_if_needed(|renderer| {
        renderer.render(&mut buffer, WIDTH as usize);
    });
    assert!(drew, "the software renderer produced no frame");
    buffer
}

fn alpha_at(buffer: &[PremultipliedRgbaColor], x: u32, y: u32) -> u8 {
    buffer[(y * WIDTH + x) as usize].alpha
}

fn pixel_at(buffer: &[PremultipliedRgbaColor], x: u32, y: u32) -> PremultipliedRgbaColor {
    buffer[(y * WIDTH + x) as usize]
}

fn total_alpha(buffer: &[PremultipliedRgbaColor]) -> u64 {
    buffer.iter().map(|pixel| pixel.alpha as u64).sum()
}

#[test]
fn renders_the_shell_off_screen() {
    // A Slint platform is process-global and bound to the creating thread, so
    // every rendering assertion lives in this single test.
    let window = install_platform();
    command_bar_is_floating(&window);
    theme_is_applied(&window);
    results_panel_adds_pixels(&window);
}

fn command_bar_is_floating(window: &Rc<MinimalSoftwareWindow>) {
    let buffer = render(window, None, Vec::new());

    // 1. The window is a floating bar: everything outside it is transparent.
    assert_eq!(alpha_at(&buffer, 2, 2), 0, "top-left should be transparent");
    assert_eq!(
        alpha_at(&buffer, WIDTH - 3, 2),
        0,
        "top-right should be transparent"
    );
    assert_eq!(
        alpha_at(&buffer, 2, HEIGHT / 4),
        0,
        "the top quarter should be transparent"
    );

    let painted = buffer.iter().filter(|pixel| pixel.alpha > 0).count();
    let ratio = painted as f32 / buffer.len() as f32;
    assert!(
        (0.05..0.25).contains(&ratio),
        "the bar should cover a small fraction of the window, got {ratio:.3}"
    );

    // 2. The bar is 750 px wide, 70 px tall, bottom-anchored with 20 px of
    //    padding: row HEIGHT - 55 crosses it, columns 24..774.
    let row = HEIGHT - 55;
    assert!(alpha_at(&buffer, WIDTH / 2, row) > 0, "bar missing");
    assert!(alpha_at(&buffer, 28, row) > 0, "left edge missing");
    assert!(alpha_at(&buffer, WIDTH - 29, row) > 0, "right edge missing");
    assert_eq!(alpha_at(&buffer, 8, row), 0, "gutter should stay empty");
    assert_eq!(
        alpha_at(&buffer, WIDTH - 9, row),
        0,
        "gutter should stay empty"
    );

    // 3. Below the bar (the 20 px bottom padding) nothing is painted either.
    assert_eq!(alpha_at(&buffer, WIDTH / 2, HEIGHT - 4), 0);
}

fn theme_is_applied(window: &Rc<MinimalSoftwareWindow>) {
    let dark = render(window, None, Vec::new());
    let light = render(window, Some("from-[#FEFEFD] to-[#F6F6F3]"), Vec::new());

    let row = HEIGHT - 55;
    let dark_pixel = pixel_at(&dark, WIDTH / 2, row);
    let light_pixel = pixel_at(&light, WIDTH / 2, row);
    assert_ne!(dark_pixel, light_pixel, "the palette was not applied");
    assert!(
        light_pixel.red > dark_pixel.red,
        "the light preset should paint lighter pixels"
    );
}

fn results_panel_adds_pixels(window: &Rc<MinimalSoftwareWindow>) {
    let empty = render(window, None, Vec::new());
    let rows = vec![
        result_row("1", "command", "New chat", "\u{2318}N", "", "sparkle", true),
        result_row("2", "app", "Terminal", "", "", "terminal", false),
        result_row("3", "workflow", "Deploy", "shell", "run", "gear", false),
    ];
    let with_rows = render(window, None, rows);

    assert!(
        total_alpha(&with_rows) > total_alpha(&empty),
        "the results panel should add painted pixels ({} vs {})",
        total_alpha(&with_rows),
        total_alpha(&empty)
    );
}

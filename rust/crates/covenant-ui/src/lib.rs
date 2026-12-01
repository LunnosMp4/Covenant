//! Covenant's Slint UI.
//!
//! This crate is the native equivalent of `src/renderer`: it owns pixels,
//! animations and input handling, never business rules. It exposes:
//!
//! * the generated Slint components (`MainWindow`, `Theme`, `ChatSurface`, …),
//! * [`theme`], which pushes the palette computed by `covenant_core` into the
//!   `Theme` global,
//! * [`model`], pure conversions from domain types to view-model structs.
//!
//! The application crate drives the event loop and owns the command bus; the
//! UI only emits callbacks and receives plain data, which keeps it testable
//! off-screen with the software renderer.

slint::include_modules!();

pub mod model;
pub mod theme;

pub use model::{
    chat_bubbles, chat_model, empty_toast, gamification_view, markdown_blocks, result_model,
    result_row, task_model, task_rows, toast,
};
pub use theme::{apply_code_theme, apply_theme};

/// Creates the main window with the default (dark Graphite) theme applied.
pub fn new_main_window() -> Result<MainWindow, slint::PlatformError> {
    let ui = MainWindow::new()?;
    apply_theme(&ui, None, 0.0);
    apply_code_theme(&ui, None);
    Ok(ui)
}

/// Standard window geometry from `03-design-system-audit.md` §3.1:
/// `max(800, .8 * workArea.width)` × `max(520, .8 * workArea.height)`,
/// bottom-centred with a 48 px gap.
pub fn window_geometry(work_area: (u32, u32)) -> (u32, u32) {
    let width = ((work_area.0 as f32 * 0.8) as u32).max(800);
    let height = ((work_area.1 as f32 * 0.8) as u32).max(520);
    (width, height)
}

/// The suggestion row height used to size the results panel.
pub const RESULT_ROW_HEIGHT: u32 = 44;

/// Height the window must reserve for `rows` results plus the bar and gaps.
pub fn surface_window_height(rows: usize, surface: Option<u32>) -> u32 {
    let rows = rows as u32 * RESULT_ROW_HEIGHT;
    let mut height = 70 + 20; // bar + bottom padding
    if rows > 0 {
        height += rows + 20 + 8;
    }
    if let Some(surface) = surface {
        height += surface + 8;
    }
    height.max(160)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_geometry_has_minimums() {
        assert_eq!(window_geometry((640, 400)), (800, 520));
        assert_eq!(window_geometry((1920, 1080)), (1536, 864));
    }

    #[test]
    fn surface_height_grows_with_results() {
        assert_eq!(surface_window_height(0, None), 90);
        assert_eq!(surface_window_height(3, None), 90 + 132 + 28);
        assert_eq!(surface_window_height(0, Some(300)), 398);
    }
}

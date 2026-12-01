//! Covenant's native design system for egui 0.37.
//!
//! This crate is the rendering contract shared by every native surface. It is
//! a pixel-faithful port of the Electron/React UI and deliberately contains no
//! application state: build a [`theme::UiTheme`] from the persisted
//! `themeGradient`, call [`fonts::install`] once at startup, then paint with
//! the recipes in [`components`] and the vector set in [`icons`].
//!
//! * [`theme`] — colour roles, neutral/semantic ramps, shadows, type scale.
//! * [`motion`] — critically damped springs and `EASE_OUT` from the audit.
//! * [`fonts`] — system font discovery (Inter/Segoe/Cascadia…) with fallbacks.
//! * [`icons`] — 51 Feather/Lucide glyphs drawn with `Painter` primitives.
//! * [`components`] — glass panels, buttons, toggles, cards, inputs, rules.
//!
//! Fidelity rules: every derived colour comes from `covenant-core`, every
//! radius/spacing/duration is the source value, and the crate never panics on
//! missing platform resources (no fonts, no display, zero-sized rects).

#![forbid(unsafe_code)]
#![warn(missing_debug_implementations)]

pub mod components;
pub mod fonts;
pub mod icons;
pub mod markdown;
pub mod motion;
pub mod theme;

pub use icons::Icon;
pub use theme::UiTheme;

#[cfg(test)]
mod tests {
    use super::*;
    use components::{
        focus_ring, glass_panel, icon_button, kbd, primary_button, section_card, text_input, toggle,
    };
    use egui::{Context, Pos2, RawInput, Rect, Vec2};

    fn input() -> RawInput {
        RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(1024.0, 720.0))),
            ..Default::default()
        }
    }

    #[test]
    fn headless_frame_paints_the_design_system() {
        let theme = UiTheme::default();
        let ctx = Context::default();
        let mut enabled = true;
        let mut text = String::from("Covenant");

        let mut output = ctx.run_ui(input(), |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    // Command bar panel (135° gradient, hairline, 2 shadows).
                    let bar = Rect::from_min_size(Pos2::new(137.0, 40.0), Vec2::new(750.0, 70.0));
                    glass_panel(ui.painter(), bar, theme::radius::BAR, &theme, true, true, 2);

                    // Icon row, including active/disabled states.
                    for (index, icon) in Icon::ALL.iter().enumerate() {
                        let x = 24.0 + (index % 24) as f32 * 34.0;
                        let y = 140.0 + (index / 24) as f32 * 34.0;
                        let _ = icon_button(
                            ui,
                            Rect::from_min_size(Pos2::new(x, y), Vec2::splat(32.0)),
                            *icon,
                            index % 7 == 0,
                            index % 11 != 0,
                            &theme,
                        );
                    }

                    ui.scope_builder(
                        egui::UiBuilder::new().max_rect(Rect::from_min_size(
                            Pos2::new(24.0, 380.0),
                            Vec2::new(420.0, 300.0),
                        )),
                        |ui| {
                            let _ = primary_button(ui, &theme, "Send", true);
                            ui.add_space(8.0);
                            let _ = toggle(ui, &theme, &mut enabled);
                            ui.add_space(8.0);
                            let _ = kbd(ui, "⌘K");
                            ui.add_space(8.0);
                            let _ = section_card(
                                ui,
                                &theme,
                                "Appearance",
                                "Theme and interface density",
                                |ui| {
                                    let _ = text_input(
                                        ui,
                                        &theme,
                                        "demo",
                                        &mut text,
                                        "Search settings…",
                                    );
                                },
                            );
                        },
                    );

                    focus_ring(ui.painter(), bar, &theme);
                });
        });

        output.textures_delta.clear();
        assert!(!output.shapes.is_empty(), "no shapes were produced");
        assert!(output.shapes.len() > 40, "{} shapes", output.shapes.len());
        assert!(enabled, "toggle must not flip without input");
        assert_eq!(text, "Covenant");
    }

    #[test]
    fn light_theme_also_paints() {
        let theme = UiTheme::from_gradient(Some("from-[#FBFCFD] to-[#EFF3F8]"));
        let ctx = Context::default();
        let mut output = ctx.run_ui(input(), |ui| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ui, |ui| {
                    let rect = Rect::from_min_size(Pos2::new(40.0, 40.0), Vec2::new(300.0, 200.0));
                    glass_panel(ui.painter(), rect, 16.0, &theme, true, true, 1);
                    ui.painter().text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        "Mist",
                        theme::chat_font(),
                        theme.n100(),
                    );
                });
        });
        output.textures_delta.clear();
        assert!(!output.shapes.is_empty());
    }
}

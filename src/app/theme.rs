//! Status colors and the colored status label shared by the panels.
//! The dark values are the ones the panels used before; the light
//! values are the same hues darkened for a light background.

use super::*;

/// A kind of status shown as colored text.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Status {
    Running,
    Stopped,
    Stopping,
    NotRunning,
    Connected,
    NotConnected,
    Warning,
    Error,
    Accent,
    Conflict,
}

impl Status {
    pub(super) fn color(self, dark_mode: bool) -> egui::Color32 {
        match self {
            Self::Running | Self::Connected => {
                if dark_mode {
                    egui::Color32::from_rgb(80, 200, 120)
                } else {
                    egui::Color32::from_rgb(22, 128, 62)
                }
            }
            Self::Stopping | Self::Warning => {
                if dark_mode {
                    egui::Color32::from_rgb(230, 170, 60)
                } else {
                    egui::Color32::from_rgb(160, 100, 0)
                }
            }
            Self::Stopped | Self::NotRunning | Self::NotConnected => {
                if dark_mode {
                    egui::Color32::GRAY
                } else {
                    egui::Color32::from_rgb(95, 95, 95)
                }
            }
            Self::Error => {
                if dark_mode {
                    egui::Color32::from_rgb(255, 110, 110)
                } else {
                    egui::Color32::from_rgb(176, 32, 32)
                }
            }
            Self::Accent => {
                if dark_mode {
                    egui::Color32::from_rgb(90, 170, 255)
                } else {
                    egui::Color32::from_rgb(0, 95, 184)
                }
            }
            // The port-conflict banner's paler yellow, kept apart
            // from Warning's deeper one.
            Self::Conflict => {
                if dark_mode {
                    egui::Color32::from_rgb(230, 200, 90)
                } else {
                    egui::Color32::from_rgb(148, 112, 0)
                }
            }
        }
    }
}

/// The status color for the theme currently in effect in `ui`.
pub(super) fn status_color(ui: &egui::Ui, status: Status) -> egui::Color32 {
    status.color(ui.visuals().dark_mode)
}

/// A label in the status color for the theme currently in effect.
pub(super) fn status_label(
    ui: &mut egui::Ui,
    status: Status,
    text: impl Into<egui::RichText>,
) -> egui::Response {
    let color = status_color(ui, status);
    ui.colored_label(color, text)
}

/// The text color of a field whose current text is invalid: the
/// red the launch-options editor used, darkened in light mode
/// like the status colors. None while the field is valid, which
/// keeps the theme's normal text color.
pub(super) fn invalid_field_color(dark_mode: bool, valid: bool) -> Option<egui::Color32> {
    if valid {
        None
    } else if dark_mode {
        Some(egui::Color32::from_rgb(255, 110, 110))
    } else {
        Some(egui::Color32::from_rgb(190, 30, 30))
    }
}

/// A card of the side column: a group frame with a strong
/// heading, filled to the column's width. A `None` title
/// means the contents open with their own heading row, which
/// serves as the card's heading.
pub(super) fn card(
    ui: &mut egui::Ui,
    title: Option<&str>,
    add_contents: impl FnOnce(&mut egui::Ui),
) {
    egui::Frame::group(ui.style()).show(ui, |ui| {
        ui.set_width(ui.available_width());
        if let Some(title) = title {
            ui.strong(title);
            ui.separator();
        }
        add_contents(ui);
    });
    ui.add_space(8.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dark_values_match_the_previous_literals() {
        assert_eq!(
            Status::Running.color(true),
            egui::Color32::from_rgb(80, 200, 120)
        );
        assert_eq!(
            Status::Connected.color(true),
            egui::Color32::from_rgb(80, 200, 120)
        );
        assert_eq!(
            Status::Stopping.color(true),
            egui::Color32::from_rgb(230, 170, 60)
        );
        assert_eq!(
            Status::Warning.color(true),
            egui::Color32::from_rgb(230, 170, 60)
        );
        assert_eq!(Status::Stopped.color(true), egui::Color32::GRAY);
        assert_eq!(Status::NotRunning.color(true), egui::Color32::GRAY);
        assert_eq!(Status::NotConnected.color(true), egui::Color32::GRAY);
        assert_eq!(
            Status::Error.color(true),
            egui::Color32::from_rgb(255, 110, 110)
        );
        assert_eq!(
            Status::Accent.color(true),
            egui::Color32::from_rgb(90, 170, 255)
        );
    }

    #[test]
    fn light_values_differ_from_dark_values() {
        for status in [
            Status::Running,
            Status::Stopped,
            Status::Stopping,
            Status::NotRunning,
            Status::Connected,
            Status::NotConnected,
            Status::Warning,
            Status::Error,
            Status::Accent,
        ] {
            assert_ne!(status.color(false), status.color(true));
        }
    }
    #[test]
    fn invalid_field_dark_value_matches_the_previous_literal() {
        assert_eq!(
            invalid_field_color(true, false),
            Some(egui::Color32::from_rgb(255, 110, 110))
        );
        assert_eq!(invalid_field_color(true, true), None);
        assert_eq!(invalid_field_color(false, true), None);
        assert_ne!(
            invalid_field_color(false, false),
            invalid_field_color(true, false)
        );
    }

    #[test]
    fn conflict_color_matches_main_values() {
        assert_eq!(
            Status::Conflict.color(true),
            egui::Color32::from_rgb(230, 200, 90)
        );
        assert_eq!(
            Status::Conflict.color(false),
            egui::Color32::from_rgb(148, 112, 0)
        );
    }
}

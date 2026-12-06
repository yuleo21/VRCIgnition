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
        }
    }
}

/// The status color for the theme currently in effect in `ui`.
pub(super) fn status_color(ui: &egui::Ui, status: Status) -> egui::Color32 {
    status.color(ui.visuals().dark_mode)
}

/// A label in the status color for the theme currently in effect.
pub(super) fn status_label(ui: &mut egui::Ui, status: Status, text: impl Into<egui::RichText>) {
    let color = status_color(ui, status);
    ui.colored_label(color, text);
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
        ] {
            assert_ne!(status.color(false), status.color(true));
        }
    }
}

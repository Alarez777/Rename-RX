use std::collections::BTreeSet;
use std::fs;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::tools::Tool;

/// The user's theme preference, persisted between launches.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::Light, Self::Dark];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::System => "Follow system",
            Self::Light => "Light",
            Self::Dark => "Dark",
        }
    }

    pub(crate) fn resolve(self, system_dark: Option<bool>) -> egui::Theme {
        match self {
            Self::Dark => egui::Theme::Dark,
            Self::Light => egui::Theme::Light,
            Self::System => match system_dark {
                Some(false) => egui::Theme::Light,
                // The original app is dark by default; keep that when the
                // desktop does not expose a preference.
                Some(true) | None => egui::Theme::Dark,
            },
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum WindowControlsStyle {
    #[default]
    Automatic,
    Adwaita,
}

impl WindowControlsStyle {
    pub(crate) const ALL: [Self; 2] = [Self::Automatic, Self::Adwaita];

    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Automatic => "Automatic",
            Self::Adwaita => "GNOME (Adwaita)",
        }
    }

    /// Resolve the platform-independent preference to the implementation used
    /// today. Windows and macOS styles will be added later.
    pub(crate) fn resolved(self) -> Self {
        match self {
            Self::Automatic | Self::Adwaita => Self::Adwaita,
        }
    }
}

/// The interface scale percentage, persisted between launches.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "UiScaleWire", into = "UiScaleWire")]
pub(crate) struct UiScale(u16);

impl Default for UiScale {
    fn default() -> Self {
        Self(100)
    }
}

impl UiScale {
    /// Same limits as egui's native keyboard zoom.
    const MIN_PERCENT: u16 = 20;
    const MAX_PERCENT: u16 = 500;

    pub(crate) const ALL: [Self; 5] = [Self(90), Self(100), Self(110), Self(125), Self(150)];

    pub(crate) const fn from_percent(percent: u16) -> Self {
        if percent < Self::MIN_PERCENT {
            Self(Self::MIN_PERCENT)
        } else if percent > Self::MAX_PERCENT {
            Self(Self::MAX_PERCENT)
        } else {
            Self(percent)
        }
    }

    #[expect(
        clippy::as_conversions,
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "the rounded value is clamped to the 20..=500 percent range"
    )]
    pub(crate) fn from_zoom_factor(factor: f32) -> Self {
        let percent = (factor * 100.0)
            .round()
            .clamp(f32::from(Self::MIN_PERCENT), f32::from(Self::MAX_PERCENT));
        Self(percent as u16)
    }

    pub(crate) const fn percent(self) -> u16 {
        self.0
    }

    pub(crate) fn label(self) -> String {
        format!("{}%", self.percent())
    }

    pub(crate) fn factor(self) -> f32 {
        f32::from(self.0) / 100.0
    }
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(untagged)]
enum UiScaleWire {
    Percent(u16),
    Legacy(LegacyUiScale),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum LegacyUiScale {
    Small,
    Normal,
    Large,
    ExtraLarge,
    Largest,
}

impl From<UiScaleWire> for UiScale {
    fn from(wire: UiScaleWire) -> Self {
        match wire {
            UiScaleWire::Percent(percent) => Self::from_percent(percent),
            UiScaleWire::Legacy(legacy) => Self::from_percent(match legacy {
                LegacyUiScale::Small => 90,
                LegacyUiScale::Normal => 100,
                LegacyUiScale::Large => 110,
                LegacyUiScale::ExtraLarge => 125,
                LegacyUiScale::Largest => 150,
            }),
        }
    }
}

impl From<UiScale> for UiScaleWire {
    fn from(scale: UiScale) -> Self {
        Self::Percent(scale.0)
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub(crate) struct Settings {
    pub(crate) theme: ThemePreference,
    pub(crate) window_controls: WindowControlsStyle,
    pub(crate) ui_scale: UiScale,
    /// Tools hidden from the rule panel. Storing only hidden tools keeps new
    /// tools visible when they are added in a later version.
    pub(crate) hidden_tools: BTreeSet<Tool>,
}

impl Settings {
    pub(crate) fn path() -> Option<PathBuf> {
        Some(
            crate::integration::config_home()?
                .join("rename-rx")
                .join("settings.json"),
        )
    }

    pub(crate) fn load() -> Self {
        let Some(path) = Self::path() else {
            return Self::default();
        };

        let Ok(contents) = fs::read_to_string(&path) else {
            return Self::default();
        };

        serde_json::from_str(&contents).unwrap_or_else(|error| {
            log::warn!("could not parse {}: {error}", path.display());
            Self::default()
        })
    }

    pub(crate) fn save(&self) {
        let Some(path) = Self::path() else {
            return;
        };

        if let Some(parent) = path.parent()
            && let Err(error) = fs::create_dir_all(parent)
        {
            log::warn!("could not create {}: {error}", parent.display());
            return;
        }

        let Ok(contents) = serde_json::to_string_pretty(self) else {
            log::warn!("could not encode settings");
            return;
        };

        // Write through a temporary file so a crash cannot leave a truncated
        // settings file behind.
        let temporary = path.with_extension("json.tmp");
        if let Err(error) = fs::write(&temporary, contents) {
            log::warn!("could not write {}: {error}", temporary.display());
            return;
        }

        if let Err(error) = fs::rename(&temporary, &path) {
            log::warn!("could not save {}: {error}", path.display());
            let _ = fs::remove_file(&temporary);
        }
    }
}

/// `Some(true)` means dark, `Some(false)` means light, and `None` means the
/// desktop did not report a preference.
pub(crate) fn detect_system_dark() -> Option<bool> {
    match dark_light::detect() {
        Ok(dark_light::Mode::Dark) => Some(true),
        Ok(dark_light::Mode::Light) => Some(false),
        Ok(dark_light::Mode::Unspecified) | Err(_) => None,
    }
}

pub(crate) fn watch_system_theme() -> Option<dark_light::Watcher> {
    dark_light::subscribe().ok()
}

pub(crate) fn mode_to_dark(mode: dark_light::Mode) -> Option<bool> {
    match mode {
        dark_light::Mode::Dark => Some(true),
        dark_light::Mode::Light => Some(false),
        dark_light::Mode::Unspecified => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn old_settings_without_hidden_tools_show_every_tool() {
        let settings: Settings =
            serde_json::from_str(r#"{"theme":"light","window_controls":"adwaita"}"#).unwrap();

        assert!(settings.hidden_tools.is_empty());
        assert_eq!(settings.ui_scale, UiScale::default());
    }

    #[test]
    fn ui_scale_round_trips() {
        let scales = [
            UiScale::from_percent(130),
            UiScale::from_percent(150),
            UiScale::from_percent(500),
        ];
        for scale in scales {
            let settings = Settings {
                ui_scale: scale,
                ..Settings::default()
            };

            let json = serde_json::to_string(&settings).unwrap();
            let restored: Settings = serde_json::from_str(&json).unwrap();

            assert!(json.contains(&format!("\"ui_scale\":{}", scale.percent())));
            assert_eq!(restored.ui_scale, scale);
        }
    }

    #[test]
    fn legacy_ui_scale_names_load_as_percentages() {
        let legacy = [
            ("small", 90),
            ("normal", 100),
            ("large", 110),
            ("extra_large", 125),
            ("largest", 150),
        ];
        for (name, percent) in legacy {
            let json = format!(r#"{{"ui_scale":"{name}"}}"#);
            let settings: Settings = serde_json::from_str(&json).unwrap();
            assert_eq!(settings.ui_scale.percent(), percent, "{name}");
        }
    }

    #[test]
    fn zoom_factor_round_trips_to_percent() {
        for percent in [20, 90, 100, 110, 125, 150, 500] {
            let scale = UiScale::from_percent(percent);
            assert_eq!(UiScale::from_zoom_factor(scale.factor()), scale);
        }
        assert_eq!(UiScale::from_zoom_factor(1.4).percent(), 140);
        assert_eq!(UiScale::from_percent(1).percent(), 20);
        assert_eq!(UiScale::from_percent(9999).percent(), 500);
    }

    #[test]
    fn hidden_tools_round_trip() {
        let settings = Settings {
            hidden_tools: BTreeSet::from([Tool::Replace, Tool::Serialize]),
            ..Settings::default()
        };

        let json = serde_json::to_string(&settings).unwrap();
        let restored: Settings = serde_json::from_str(&json).unwrap();

        assert!(json.contains("\"hidden_tools\""));
        assert_eq!(restored.hidden_tools, settings.hidden_tools);
    }
}

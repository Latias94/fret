use winit::window::Theme;

use super::HostEnvironment;

const APPEARANCE: &str = "org.freedesktop.appearance";
const DESKTOP: &str = "org.gnome.desktop.interface";
const ACCESSIBILITY: &str = "org.gnome.desktop.a11y.interface";
#[cfg(target_os = "linux")]
const READ_ALL_NAMESPACES: &[&str] = &[APPEARANCE, DESKTOP, ACCESSIBILITY];

#[derive(Clone, Copy)]
enum Setting {
    Choice(u32),
    Toggle(bool),
    Scale(f64),
}

impl Setting {
    fn enabled(self) -> Option<bool> {
        match self {
            Self::Choice(0) | Self::Toggle(false) => Some(false),
            Self::Choice(1) | Self::Toggle(true) => Some(true),
            _ => None,
        }
    }

    fn scale(self) -> Option<f32> {
        match self {
            Self::Scale(value) => {
                let scale = value as f32;
                (scale.is_finite() && scale > 0.0).then_some(scale)
            }
            _ => None,
        }
    }
}

fn apply(
    environment: &mut HostEnvironment,
    mut setting: impl FnMut(&str, &str) -> Option<Setting>,
) {
    environment.theme = match setting(APPEARANCE, "color-scheme") {
        Some(Setting::Choice(1)) => Some(Theme::Dark),
        Some(Setting::Choice(2)) => Some(Theme::Light),
        _ => environment.theme,
    };
    environment.high_contrast = setting(APPEARANCE, "contrast")
        .and_then(Setting::enabled)
        .or_else(|| setting(ACCESSIBILITY, "high-contrast").and_then(Setting::enabled))
        .unwrap_or_default();
    environment.reduced_motion = setting(APPEARANCE, "reduced-motion")
        .and_then(Setting::enabled)
        .or_else(|| {
            setting(DESKTOP, "enable-animations")
                .and_then(Setting::enabled)
                .map(|enabled| !enabled)
        })
        .unwrap_or_default();
    environment.reduced_transparency = setting(APPEARANCE, "reduced-transparency")
        .and_then(Setting::enabled)
        .or_else(|| {
            setting(DESKTOP, "enable-transparency")
                .and_then(Setting::enabled)
                .map(|enabled| !enabled)
        })
        .unwrap_or_default();
    environment.text_scale_factor = setting(APPEARANCE, "text-scaling-factor")
        .and_then(Setting::scale)
        .or_else(|| setting(DESKTOP, "text-scaling-factor").and_then(Setting::scale))
        .unwrap_or(1.0);
}

#[cfg(target_os = "linux")]
pub(super) fn read(environment: &mut HostEnvironment) {
    use std::{collections::HashMap, time::Duration};

    use zbus::{blocking::connection, zvariant::OwnedValue};

    type Settings = HashMap<String, HashMap<String, OwnedValue>>;
    let load = || -> zbus::Result<Settings> {
        let connection = connection::Builder::session()?
            .method_timeout(Duration::from_millis(250))
            .build()?;
        let reply = connection.call_method(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            Some("org.freedesktop.portal.Settings"),
            "ReadAll",
            &READ_ALL_NAMESPACES,
        )?;
        reply.body().deserialize()
    };
    if let Ok(settings) = load() {
        apply(environment, |namespace, name| {
            let value = settings.get(namespace)?.get(name)?;
            u32::try_from(value)
                .ok()
                .map(Setting::Choice)
                .or_else(|| bool::try_from(value).ok().map(Setting::Toggle))
                .or_else(|| f64::try_from(value).ok().map(Setting::Scale))
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn read_all_body_has_array_of_strings_signature() {
        let message = zbus::Message::method_call("/org/freedesktop/portal/desktop", "ReadAll")
            .unwrap()
            .build(&READ_ALL_NAMESPACES)
            .unwrap();
        assert_eq!(message.body().signature().to_string(), "as");
    }

    #[test]
    fn portal_appearance_settings_take_precedence_over_desktop_defaults() {
        let mut environment = HostEnvironment {
            theme: Some(Theme::Light),
            ..Default::default()
        };
        apply(&mut environment, |namespace, key| match (namespace, key) {
            (APPEARANCE, "color-scheme" | "contrast" | "reduced-motion") => {
                Some(Setting::Choice(1))
            }
            (APPEARANCE, "reduced-transparency") => Some(Setting::Toggle(true)),
            (APPEARANCE, "text-scaling-factor") => Some(Setting::Scale(1.25)),
            (DESKTOP, "text-scaling-factor") => Some(Setting::Scale(2.0)),
            _ => None,
        });
        assert_eq!(environment.theme, Some(Theme::Dark));
        assert!(
            environment.high_contrast
                && environment.reduced_motion
                && environment.reduced_transparency
        );
        assert_eq!(environment.text_scale_factor, 1.25);
    }

    #[test]
    fn portal_uses_desktop_fallbacks_and_ignores_malformed_values() {
        let mut environment = HostEnvironment {
            theme: Some(Theme::Light),
            ..Default::default()
        };
        apply(&mut environment, |namespace, key| match (namespace, key) {
            (APPEARANCE, "color-scheme" | "contrast") => Some(Setting::Choice(99)),
            (APPEARANCE, "text-scaling-factor") => Some(Setting::Scale(f64::NAN)),
            (ACCESSIBILITY, "high-contrast") => Some(Setting::Toggle(true)),
            (DESKTOP, "enable-animations") => Some(Setting::Toggle(false)),
            (DESKTOP, "text-scaling-factor") => Some(Setting::Scale(-1.0)),
            _ => None,
        });
        assert_eq!(environment.theme, Some(Theme::Light));
        assert!(environment.high_contrast && environment.reduced_motion);
        assert!(!environment.reduced_transparency);
        assert_eq!(environment.text_scale_factor, 1.0);
    }
}

use fret_core::layout::{Direction, Edges};
use fret_data::{Breakpoints, ColorScheme, SurfaceEnvironment, frame::SurfaceFrameInput};
use winit::window::{Theme, Window};

use super::{HostApp, HostedSurface, SurfaceCoordinates};
use crate::dock::SurfaceId;

/// Preferences for one native window. Insets use platform logical pixels before UI zoom.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostEnvironment {
    pub theme: Option<Theme>,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub locale: Option<String>,
    pub safe_area: Edges<f32>,
    pub breakpoints: Breakpoints,
}

impl HostEnvironment {
    pub(super) fn native(window: &Window) -> Self {
        let mut environment = Self {
            theme: window.theme(),
            locale: sys_locale::get_locale(),
            ..Self::default()
        };
        environment.read_accessibility(window);
        environment
    }

    pub(super) fn refresh(&mut self, mut observed: Self, theme: Option<Theme>) -> bool {
        observed.theme = theme.or(observed.theme).or(self.theme);
        if *self == observed {
            return false;
        }
        *self = observed;
        true
    }

    pub(super) fn sync(
        &self,
        surface: SurfaceId,
        ui: &mut HostedSurface,
        app: &mut impl HostApp,
        input: &mut SurfaceFrameInput,
        coordinates: SurfaceCoordinates,
    ) -> Edges<f32> {
        let mut preferences = self.clone();
        app.environment(surface, &mut preferences);
        let mapping = coordinates.mapping_with_safe_area(preferences.safe_area);
        *input = input.with_mapping(mapping);
        let mut environment =
            SurfaceEnvironment::for_mapping(mapping).with_breakpoints(preferences.breakpoints);
        environment.color_scheme = Some(match preferences.theme {
            Some(Theme::Dark) => ColorScheme::Dark,
            _ => ColorScheme::Light,
        });
        environment.high_contrast = preferences.high_contrast;
        ui.store
            .set_surface_environment(&ui.tree, ui.root, environment);
        ui.tree.set_reduced_motion(preferences.reduced_motion);
        let locale = preferences.locale.as_deref();
        ui.store
            .set_system_locale(locale, document_direction(locale));
        preferences.safe_area
    }

    #[cfg(target_os = "macos")]
    fn read_accessibility(&mut self, window: &Window) {
        use objc2_app_kit::{NSApplication, NSWorkspace};
        use objc2_foundation::MainThreadMarker;
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let workspace = NSWorkspace::sharedWorkspace();
        self.high_contrast = workspace.accessibilityDisplayShouldIncreaseContrast();
        self.reduced_motion = workspace.accessibilityDisplayShouldReduceMotion();
        let Some(main) = MainThreadMarker::new() else {
            return;
        };
        let Ok(RawWindowHandle::AppKit(handle)) =
            window.window_handle().map(|handle| handle.as_raw())
        else {
            return;
        };
        let application = NSApplication::sharedApplication(main);
        let windows = application.windows();
        let view = windows
            .to_vec()
            .into_iter()
            .filter_map(|window| window.contentView())
            .find(|view| std::ptr::from_ref(&**view).cast_mut().cast() == handle.ns_view.as_ptr());
        if let Some(view) = view {
            let insets = view.safeAreaInsets();
            self.safe_area = Edges {
                left: insets.left as f32,
                right: insets.right as f32,
                top: insets.top as f32,
                bottom: insets.bottom as f32,
            };
        }
    }

    #[cfg(target_os = "windows")]
    fn read_accessibility(&mut self, _: &Window) {
        let root = windows_registry::CURRENT_USER;
        self.high_contrast = root
            .open(r"Control Panel\Accessibility\HighContrast")
            .and_then(|key| key.get_string("Flags"))
            .ok()
            .and_then(|flags| flags.parse::<u32>().ok())
            .is_some_and(|flags| flags & 1 != 0);
        self.reduced_motion = root
            .open(r"Control Panel\Desktop\WindowMetrics")
            .and_then(|key| key.get_string("MinAnimate"))
            .is_ok_and(|enabled| enabled == "0");
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn read_accessibility(&mut self, _: &Window) {}
}

fn document_direction(locale: Option<&str>) -> Direction {
    let mut subtags = locale.unwrap_or_default().split(['-', '_']);
    let language = subtags.next().unwrap_or_default();
    let rtl = match subtags.next().filter(|subtag| subtag.len() == 4) {
        Some(script) => ["Arab", "Hebr", "Syrc", "Thaa", "Nkoo", "Adlm", "Rohg"]
            .iter()
            .any(|name| name.eq_ignore_ascii_case(script)),
        None => ["ar", "dv", "fa", "he", "iw", "ps", "sd", "ug", "ur", "yi"]
            .iter()
            .any(|name| name.eq_ignore_ascii_case(language)),
    };
    if rtl { Direction::Rtl } else { Direction::Ltr }
}

#[cfg(test)]
#[path = "../../tests/support/native_environment.rs"]
mod tests;

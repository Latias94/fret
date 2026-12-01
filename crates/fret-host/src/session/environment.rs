use fret_core::layout::{Direction, Edges};
use fret_data::{PathOrigin, UiValue, frame::SurfaceFrameInput, patch::set_environment};
use winit::window::{Theme, Window};

use super::{HostApp, HostedSurface};
use crate::dock::SurfaceId;

/// Preferences for one native window. Insets use platform logical pixels before UI zoom.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct HostEnvironment {
    pub theme: Option<Theme>,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub locale: Option<String>,
    pub safe_area: Edges<f32>,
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
        zoom: f64,
    ) {
        let mut preferences = self.clone();
        app.environment(surface, &mut preferences);
        let Edges {
            left,
            right,
            top,
            bottom,
        } = preferences.safe_area;
        let unzoom = |edge: f32| {
            if edge.is_finite() {
                edge.max(0.0) / zoom as f32
            } else {
                0.0
            }
        };
        input.viewport.safe_area = Edges {
            left: unzoom(left),
            right: unzoom(right),
            top: unzoom(top),
            bottom: unzoom(bottom),
        };
        let breakpoint = match input.viewport.size[0] {
            width if width < 640.0 => "sm",
            width if width < 1024.0 => "md",
            _ => "lg",
        };
        set_environment(&mut ui.store, input.viewport, breakpoint);
        for (name, value) in [
            (
                "$env.color-scheme",
                match preferences.theme {
                    Some(Theme::Dark) => "dark",
                    _ => "light",
                }
                .into(),
            ),
            (
                "$env.high-contrast",
                UiValue::Bool(preferences.high_contrast),
            ),
            ("$env.scale", UiValue::F64(f64::from(input.scale_factor()))),
        ] {
            let path = ui.store.path_with_origin(name, PathOrigin::Token);
            let _ = ui.store.set(path, value);
        }
        ui.tree.set_reduced_motion(preferences.reduced_motion);
        let locale = preferences.locale.as_deref();
        ui.store
            .set_system_locale(locale, document_direction(locale));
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

use fret_core::layout::{Edges, RootSizing, ViewportMetrics};
use fret_data::{
    Breakpoints, ColorScheme, SurfaceEnvironment, frame::SurfaceFrameInput,
    i18n::document_direction,
};
use winit::window::{Theme, Window};

use super::{HostApp, HostedSurface, SurfaceCoordinates};
use crate::SurfaceId;

#[cfg(any(target_os = "linux", test))]
mod portal;

/// Preferences for one native window. Insets use platform logical pixels before UI zoom.
#[derive(Debug, Clone, PartialEq)]
pub struct HostEnvironment {
    pub theme: Option<Theme>,
    pub high_contrast: bool,
    pub reduced_motion: bool,
    pub reduced_transparency: bool,
    pub text_scale_factor: f32,
    pub locale: Option<String>,
    pub safe_area: Edges<f32>,
    pub breakpoints: Breakpoints,
}

impl Default for HostEnvironment {
    fn default() -> Self {
        Self {
            theme: None,
            high_contrast: false,
            reduced_motion: false,
            reduced_transparency: false,
            text_scale_factor: 1.0,
            locale: None,
            safe_area: Edges::default(),
            breakpoints: Breakpoints::default(),
        }
    }
}

impl HostEnvironment {
    pub(super) fn native(window: &Window, theme: Option<Theme>, cached: Option<&Self>) -> Self {
        let mut environment = Self {
            theme: theme.or_else(|| window.theme()),
            locale: sys_locale::get_locale(),
            ..Self::default()
        };
        environment.read_accessibility(window, cached);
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
        let environment = if input.root_sizing == RootSizing::Pane {
            input.mapping().map_or_else(
                || {
                    SurfaceEnvironment::new(
                        ViewportMetrics::new(input.viewport.size),
                        mapping.dpi(),
                        mapping.scale(),
                    )
                },
                SurfaceEnvironment::for_mapping,
            )
        } else {
            *input = input.with_mapping(mapping);
            SurfaceEnvironment::for_mapping(mapping)
        };
        let mut environment = environment
            .with_breakpoints(preferences.breakpoints)
            .with_font_scale(preferences.text_scale_factor);
        environment.color_scheme = Some(match preferences.theme {
            Some(Theme::Dark) => ColorScheme::Dark,
            _ => ColorScheme::Light,
        });
        environment.high_contrast = preferences.high_contrast;
        environment.reduced_transparency = preferences.reduced_transparency;
        environment.reduced_motion = Some(preferences.reduced_motion);
        input.viewport.root_font_size = environment.viewport.root_font_size;
        ui.store
            .set_surface_environment(&ui.tree, ui.root, environment);
        ui.tree.set_reduced_motion(preferences.reduced_motion);
        let locale = preferences.locale.as_deref();
        ui.store
            .set_system_locale(locale, document_direction(locale));
        preferences.safe_area
    }

    #[cfg(target_os = "macos")]
    fn read_accessibility(&mut self, window: &Window, _: Option<&Self>) {
        use objc2_app_kit::{NSApplication, NSWorkspace};
        use objc2_foundation::MainThreadMarker;
        use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

        let workspace = NSWorkspace::sharedWorkspace();
        self.high_contrast = workspace.accessibilityDisplayShouldIncreaseContrast();
        self.reduced_motion = workspace.accessibilityDisplayShouldReduceMotion();
        self.reduced_transparency = workspace.accessibilityDisplayShouldReduceTransparency();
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
    fn read_accessibility(&mut self, _: &Window, _: Option<&Self>) {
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
        self.reduced_transparency = root
            .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .and_then(|key| key.get_u32("EnableTransparency"))
            .is_ok_and(|enabled| enabled == 0);
        if let Ok(percent) = root
            .open(r"Software\Microsoft\Accessibility")
            .and_then(|key| key.get_u32("TextScaleFactor"))
            && percent > 0
        {
            self.text_scale_factor = percent as f32 / 100.0;
        }
    }

    #[cfg(target_os = "linux")]
    fn read_accessibility(&mut self, _: &Window, cached: Option<&Self>) {
        if let Some(cached) = cached {
            self.theme = cached.theme.or(self.theme);
            self.high_contrast = cached.high_contrast;
            self.reduced_motion = cached.reduced_motion;
            self.reduced_transparency = cached.reduced_transparency;
            self.text_scale_factor = cached.text_scale_factor;
        } else {
            portal::read(self);
        }
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    fn read_accessibility(&mut self, _: &Window, _: Option<&Self>) {}
}

#[cfg(test)]
#[path = "../../tests/support/native_environment.rs"]
mod tests;

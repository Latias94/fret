use winit::{error::ExternalError, window::Window};

use super::{
    Fullscreen, HostApp, HostCommand, Icon, ResizeDirection, UserAttentionType, WindowLevel,
};
use crate::dock::HostWindowId;

#[derive(Debug)]
pub(super) enum WindowAction {
    Title(String),
    Icon(Option<Icon>),
    Maximized(bool),
    Minimized(bool),
    Fullscreen(Option<Fullscreen>),
    Drag,
    DragResize(ResizeDirection),
    Level(WindowLevel),
    Attention(Option<UserAttentionType>),
    DocumentEdited(bool),
}

impl WindowAction {
    pub(super) fn apply(self, window: &Window) -> Result<(), ExternalError> {
        match self {
            Self::Title(title) => window.set_title(&title),
            Self::Icon(icon) => window.set_window_icon(icon),
            Self::Maximized(maximized) => window.set_maximized(maximized),
            Self::Minimized(minimized) => window.set_minimized(minimized),
            Self::Fullscreen(fullscreen) => window.set_fullscreen(fullscreen),
            Self::Drag => window.drag_window()?,
            Self::DragResize(direction) => window.drag_resize_window(direction)?,
            Self::Level(level) => window.set_window_level(level),
            Self::Attention(request) => window.request_user_attention(request),
            Self::DocumentEdited(edited) => {
                #[cfg(target_os = "macos")]
                {
                    use winit::platform::macos::WindowExtMacOS;
                    window.set_document_edited(edited);
                }
                #[cfg(not(target_os = "macos"))]
                let _ = edited;
            }
        }
        Ok(())
    }
}

/// Dispatches native window actions and returns commands handled by the session itself.
pub(super) fn dispatch_window_action(
    command: HostCommand,
    app: &mut impl HostApp,
    apply: impl FnOnce(HostWindowId, WindowAction) -> Result<(), ExternalError>,
) -> Option<HostCommand> {
    use HostCommand::*;
    let (window, action) = match command {
        SetTitle { window, title } if title.contains('\0') => {
            app.on_error(window, "window title must not contain NUL bytes");
            return None;
        }
        SetTitle { window, title } => (window, WindowAction::Title(title)),
        SetIcon { window, icon } => (window, WindowAction::Icon(icon)),
        SetMaximized { window, maximized } => (window, WindowAction::Maximized(maximized)),
        SetMinimized { window, minimized } => (window, WindowAction::Minimized(minimized)),
        SetFullscreen { window, fullscreen } => (window, WindowAction::Fullscreen(fullscreen)),
        DragWindow { window } => (window, WindowAction::Drag),
        DragResizeWindow { window, direction } => (window, WindowAction::DragResize(direction)),
        SetWindowLevel { window, level } => (window, WindowAction::Level(level)),
        RequestUserAttention { window, request } => (window, WindowAction::Attention(request)),
        SetDocumentEdited { window, edited } => (window, WindowAction::DocumentEdited(edited)),
        command => return Some(command),
    };
    if let Err(error) = apply(window, action) {
        app.on_error(window, &error.to_string());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{HostCommand::*, *};

    #[derive(Default)]
    struct App {
        errors: Vec<(HostWindowId, String)>,
    }

    impl HostApp for App {
        fn on_error(&mut self, window: HostWindowId, error: &str) {
            self.errors.push((window, error.to_owned()));
        }
    }

    #[test]
    fn set_title_with_nul_reports_an_error_for_the_target_window() {
        let window = HostWindowId(6);
        let command = SetTitle {
            window,
            title: "Quarterly\0Report".into(),
        };
        let mut app = App::default();
        assert!(
            dispatch_window_action(command, &mut app, |_, _| {
                panic!("invalid title reached the native window action");
            })
            .is_none()
        );
        assert_eq!(
            app.errors,
            [(window, "window title must not contain NUL bytes".to_owned())]
        );
    }

    #[test]
    fn window_controls_address_the_requested_window_and_keep_their_payloads() {
        let window = HostWindowId(6);
        let commands = [
            SetTitle {
                window,
                title: "Report".into(),
            },
            SetIcon { window, icon: None },
            SetMaximized {
                window,
                maximized: true,
            },
            SetMinimized {
                window,
                minimized: false,
            },
            SetFullscreen {
                window,
                fullscreen: Some(Fullscreen::Borderless(None)),
            },
            DragWindow { window },
            DragResizeWindow {
                window,
                direction: ResizeDirection::SouthEast,
            },
            SetWindowLevel {
                window,
                level: WindowLevel::AlwaysOnTop,
            },
            RequestUserAttention {
                window,
                request: Some(UserAttentionType::Critical),
            },
            SetDocumentEdited {
                window,
                edited: true,
            },
        ];
        let mut app = App::default();
        let mut received = Vec::new();
        for command in commands {
            assert!(
                dispatch_window_action(command, &mut app, |target, action| {
                    assert_eq!(target, window);
                    received.push(action);
                    Ok(())
                })
                .is_none()
            );
        }
        assert!(matches!(
            received.as_slice(),
            [WindowAction::Title(title), WindowAction::Icon(None), WindowAction::Maximized(true),
                WindowAction::Minimized(false), WindowAction::Fullscreen(Some(Fullscreen::Borderless(None))),
                WindowAction::Drag, WindowAction::DragResize(ResizeDirection::SouthEast),
                WindowAction::Level(WindowLevel::AlwaysOnTop),
                WindowAction::Attention(Some(UserAttentionType::Critical)), WindowAction::DocumentEdited(true)]
                if title == "Report"
        ));
        assert!(matches!(
            dispatch_window_action(SnapshotWorkspace, &mut app, |_, _| panic!("window action")),
            Some(SnapshotWorkspace)
        ));
        assert!(app.errors.is_empty());
    }
}

//! When an extension takes the pointer, its input shares the gameplay pad; the plain
//! sampler keeps XInput available only for navigating F1.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum XInputRoute {
    Gameplay,
    MenuOnly,
    Off,
}

impl XInputRoute {
    pub(super) fn for_poll(dualsense_only: bool, pointer_taken: bool, mnk_bindings: bool) -> Self {
        if dualsense_only {
            Self::Off
        } else if !pointer_taken && mnk_bindings {
            Self::MenuOnly
        } else {
            Self::Gameplay
        }
    }
}

#[cfg(test)]
mod tests {
    use super::XInputRoute;

    #[test]
    fn a_taken_pointer_keeps_xinput_in_gameplay_with_bindings_loaded() {
        assert_eq!(XInputRoute::for_poll(false, true, true), XInputRoute::Gameplay);
    }

    #[test]
    fn the_plain_pointer_keeps_xinput_for_the_menu_only() {
        assert_eq!(XInputRoute::for_poll(false, false, true), XInputRoute::MenuOnly);
    }

    #[test]
    fn dualsense_only_leaves_xinput_off() {
        assert_eq!(XInputRoute::for_poll(true, true, true), XInputRoute::Off);
    }

    #[test]
    fn no_mnk_bindings_leaves_xinput_in_gameplay() {
        assert_eq!(XInputRoute::for_poll(false, false, false), XInputRoute::Gameplay);
    }
}

//! The native mouse path and what it hands the pad: raw-input aiming, the menus' and map's
//! cursor, the radial wheel, the vehicle seat's key mapping. `gameinput` asks for it through
//! this module's entry points (`taken`, `message`, `extra`, `attach`, `detach`,
//! `window_changed`, `held`).

use super::*;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicUsize};
use super::mousehook::{self, VehicleSeat};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON};

/// Native mouse capture and the state the input hook shares with it.
const DEFAULT_MOUSE_SENS: f32 = 0.0015;
const MIN_MOUSE_SENS: f32 = 0.00005;
const MAX_MOUSE_SENS: f32 = 0.05;
const DEFAULT_WHEEL_SENS: f32 = 0.008;
const MIN_WHEEL_SENS: f32 = 0.0005;
const MAX_WHEEL_SENS: f32 = 0.1;
const DEFAULT_MAP_DRAG_SENS: f32 = 2.5;
const MIN_MAP_DRAG_SENS: f32 = 0.05;
const MAX_MAP_DRAG_SENS: f32 = 50.0;
const MAP_DRAG_THRESHOLD_SQ: i32 = 16; // 4 px drag deadzone
const WHEEL_DEADZONE: f32 = 0.28;
const WHEEL_MIN_DEFLECTION: f32 = 0.90;
const WHEEL_MIN_PHASE_US: u64 = 45_000;
const WHEEL_STALL_CAP_US: u64 = 500_000;
const UI_PHASE_MIN_US: u64 = 12_000;
const UI_PHASE_FALLBACK_US: u64 = 80_000;
const HALF_F32_BITS: u32 = 0x3f00_0000;

/// The native mouse path: only with MOUSE AND KEYBOARD on in F1 (`TIDEWALK_MNK=1`), as the
/// rest of the keyboard and mouse input; `TIDEWALK_NATIVE_MOUSE=0` turns it off even then.
static NATIVE_MOUSE_ON: LazyLock<bool> = LazyLock::new(|| {
    std::env::var_os("TIDEWALK_MNK").is_some_and(|v| v == "1")
        && std::env::var_os("TIDEWALK_NATIVE_MOUSE").is_none_or(|v| v != "0")
});
static MENU_MOUSE_ON: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("TIDEWALK_MENU_MOUSE").is_none_or(|v| v != "0"));
static MOUSE_INVERT_Y: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("TIDEWALK_MOUSE_INVERT_Y").is_some_and(|v| v == "1"));
static WHEEL_SCROLL_INVERT: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("TIDEWALK_WHEEL_SCROLL_INVERT").is_some_and(|v| v == "1"));
static MAP_DRAG_INVERT: LazyLock<bool> =
    LazyLock::new(|| std::env::var_os("TIDEWALK_MAP_DRAG_INVERT").is_some_and(|v| v == "1"));
static MOUSE_SENS_BITS: LazyLock<AtomicU32> = LazyLock::new(|| {
    let sens = std::env::var("TIDEWALK_MOUSE_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_MOUSE_SENS)
        .clamp(MIN_MOUSE_SENS, MAX_MOUSE_SENS);
    AtomicU32::new(sens.to_bits())
});
static WHEEL_SENS_BITS: LazyLock<AtomicU32> = LazyLock::new(|| {
    let sens = std::env::var("TIDEWALK_WHEEL_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_WHEEL_SENS)
        .clamp(MIN_WHEEL_SENS, MAX_WHEEL_SENS);
    AtomicU32::new(sens.to_bits())
});
static MAP_DRAG_SENS_BITS: LazyLock<AtomicU32> = LazyLock::new(|| {
    let sens = std::env::var("TIDEWALK_MAP_DRAG_SENS")
        .ok()
        .and_then(|v| v.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite())
        .unwrap_or(DEFAULT_MAP_DRAG_SENS)
        .clamp(MIN_MAP_DRAG_SENS, MAX_MAP_DRAG_SENS);
    AtomicU32::new(sens.to_bits())
});

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum WheelPhase {
    #[default]
    Idle,
    PreRelease {
        rt: bool,
        start_us: u64,
        start_engine_ms: Option<u32>,
    },
    Pulse {
        rt: bool,
        start_us: u64,
        start_engine_ms: Option<u32>,
    },
    Gap {
        rt: bool,
        start_us: u64,
        start_engine_ms: Option<u32>,
    },
}

#[derive(Clone, Copy, Debug, Default)]
struct WheelState {
    active: bool,
    cursor_initialized: bool,
    cx: f32,
    cy: f32,
    wheel_rem: i32,
    scroll_steps: i32,
    phase: WheelPhase,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct RadialWheelOut {
    right_x: f32,
    right_y: f32,
    lt_override: Option<f32>,
    rt_override: Option<f32>,
}

#[derive(Clone, Copy, Debug, Default)]
struct WheelStepCtx {
    now_us: u64,
    engine_time_ms: Option<u32>,
    pad_delivered_ts: u64,
    base_lt: f32,
    base_rt: f32,
}

static WHEEL_STATE: Mutex<WheelState> = Mutex::new(WheelState {
    active: false,
    cursor_initialized: false,
    cx: 0.0,
    cy: 0.0,
    wheel_rem: 0,
    scroll_steps: 0,
    phase: WheelPhase::Idle,
});

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct MapDragStep {
    pub prev_norm: [f32; 2],
    pub cur_norm: [f32; 2],
    pub dx_px: i32,
    pub dy_px: i32,
}

#[cfg(windows)]
static WAS_MENU_OPEN: AtomicBool = AtomicBool::new(false);
static USER_WANT_CAPTURE: AtomicBool = AtomicBool::new(true);
static CAPTURED: AtomicBool = AtomicBool::new(false);
static SWALLOW_LMB: AtomicBool = AtomicBool::new(false);
static SWALLOW_RMB: AtomicBool = AtomicBool::new(false);
static SWALLOW_MMB: AtomicBool = AtomicBool::new(false);
#[cfg(windows)]
static GAME_HWND: AtomicUsize = AtomicUsize::new(0);
static RAW_DX: AtomicI32 = AtomicI32::new(0);
static RAW_DY: AtomicI32 = AtomicI32::new(0);
static MAP_DRAG_DX: AtomicI32 = AtomicI32::new(0);
static MAP_DRAG_DY: AtomicI32 = AtomicI32::new(0);
static MAP_DRAG_STEP: Mutex<Option<MapDragStep>> = Mutex::new(None);
static MAP_ZOOM_WHEEL_DELTA: AtomicI32 = AtomicI32::new(0);
static MAP_MOUSE_CURSOR_ACTIVE: AtomicBool = AtomicBool::new(false);
static UI_CURSOR_NX_BITS: AtomicU32 = AtomicU32::new(HALF_F32_BITS);
static UI_CURSOR_NY_BITS: AtomicU32 = AtomicU32::new(HALF_F32_BITS);
static LAST_CLIENT_XY: Mutex<Option<(i32, i32)>> = Mutex::new(None);
static MENU_HOVER_SEQ: AtomicU64 = AtomicU64::new(0);
static MENU_HOVER_CONSUMED_SEQ: AtomicU64 = AtomicU64::new(0);
static MAP_CURSOR_SEQ: AtomicU64 = AtomicU64::new(0);
static MAP_CURSOR_CONSUMED_SEQ: AtomicU64 = AtomicU64::new(0);
static BLEND_LATCH: Mutex<(usize, u64, i32, i32)> = Mutex::new((0, 0, 0, 0));

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum UiMode {
    #[default]
    None,
    Menu,
    Map,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum InputMode {
    F1Menu,
    Map,
    Menu,
    RadialWheel,
    Gameplay,
    Idle,
}

fn resolve_input_mode(
    f1_open: bool,
    map_active: bool,
    menu_or_paused: bool,
    radial_wheel_active: bool,
    captured: bool,
) -> InputMode {
    if f1_open {
        InputMode::F1Menu
    } else if map_active {
        InputMode::Map
    } else if menu_or_paused {
        InputMode::Menu
    } else if radial_wheel_active && captured {
        InputMode::RadialWheel
    } else if captured {
        InputMode::Gameplay
    } else {
        InputMode::Idle
    }
}

fn resolve_ui_mode(
    f1_open: bool,
    menu_mouse: bool,
    map_active: bool,
    menu_or_paused: bool,
) -> UiMode {
    if f1_open || !menu_mouse {
        UiMode::None
    } else if map_active {
        UiMode::Map
    } else if menu_or_paused {
        UiMode::Menu
    } else {
        UiMode::None
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum UiWheelPhase {
    #[default]
    Idle,
    Pulse {
        positive: bool,
        start_us: u64,
        start_engine_ms: Option<u32>,
    },
    Gap {
        positive: bool,
        start_us: u64,
        start_engine_ms: Option<u32>,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct BtnPulse {
    button: u32,
    start_us: u64,
    start_engine_ms: Option<u32>,
}

#[derive(Clone, Copy, Debug, Default)]
struct PhysMouseButtons {
    lmb: bool,
    rmb: bool,
    mmb: bool,
    xb1: bool,
    xb2: bool,
}

#[derive(Clone, Debug, Default)]
struct UiState {
    mode: UiMode,
    swallow_entry_lmb: bool,
    swallow_entry_rmb: bool,
    swallow_entry_mmb: bool,
    lmb_down: bool,
    lmb_origin: (i32, i32),
    lmb_last: (i32, i32),
    lmb_origin_norm: [f32; 2],
    lmb_last_norm: [f32; 2],
    lmb_dragged: bool,
    mmb_down: bool,
    mmb_origin: (i32, i32),
    mmb_last: (i32, i32),
    mmb_origin_norm: [f32; 2],
    mmb_last_norm: [f32; 2],
    mmb_dragged: bool,
    rmb_down: bool,
    xb1_down: bool,
    xb2_down: bool,
    pulses: Vec<BtnPulse>,
    wheel_rem: i32,
    wheel_steps: i32,
    wheel_phase: UiWheelPhase,
}

impl UiState {
    fn reset(&mut self) {
        *self = Self::default();
    }

    fn is_map_dragging(&self) -> bool {
        self.mode == UiMode::Map && (self.lmb_dragged || self.mmb_dragged)
    }

    fn is_map_button_held(&self) -> bool {
        self.mode == UiMode::Map && (self.lmb_down || self.mmb_down)
    }

    fn sync_mode(
        &mut self,
        next: UiMode,
        physical_lmb: bool,
        physical_rmb: bool,
        physical_mmb: bool,
    ) -> bool {
        if self.mode == next {
            return false;
        }
        let was_dragging = self.is_map_dragging();
        self.reset();
        self.mode = next;
        if next != UiMode::None {
            self.swallow_entry_lmb = physical_lmb;
            self.swallow_entry_rmb = physical_rmb;
            self.swallow_entry_mmb = physical_mmb;
        }
        was_dragging
    }

    fn push_pulse(&mut self, button: u32, ctx: WheelStepCtx) {
        self.pulses.retain(|p| p.button != button);
        self.pulses.push(BtnPulse {
            button,
            start_us: ctx.now_us,
            start_engine_ms: ctx.engine_time_ms,
        });
    }

    fn on_lmb_down_norm(
        &mut self,
        mode: UiMode,
        x: i32,
        y: i32,
        norm: [f32; 2],
        ctx: WheelStepCtx,
    ) {
        if mode == UiMode::None {
            self.reset();
            return;
        }
        self.mode = mode;
        if self.swallow_entry_lmb {
            return;
        }
        self.lmb_down = true;
        self.lmb_origin = (x, y);
        self.lmb_last = (x, y);
        self.lmb_origin_norm = norm;
        self.lmb_last_norm = norm;
        self.lmb_dragged = false;
        if mode == UiMode::Menu {
            self.push_pulse(A, ctx);
        }
    }

    #[cfg(test)]
    fn on_lmb_down(&mut self, mode: UiMode, x: i32, y: i32, ctx: WheelStepCtx) {
        self.on_lmb_down_norm(mode, x, y, [0.5, 0.5], ctx);
    }

    fn on_mouse_move_with_norm(
        &mut self,
        mode: UiMode,
        x: i32,
        y: i32,
        cur_norm: [f32; 2],
    ) -> (i32, i32, bool, [f32; 2]) {
        if mode != UiMode::Map {
            return (0, 0, false, cur_norm);
        }
        self.mode = mode;
        let was_dragging = self.lmb_dragged || self.mmb_dragged;
        let mut dx = 0;
        let mut dy = 0;
        let mut moved_from_lmb = false;
        let mut step_prev_norm = cur_norm;

        if self.lmb_down {
            if !self.lmb_dragged {
                let ddx = x - self.lmb_origin.0;
                let ddy = y - self.lmb_origin.1;
                if ddx * ddx + ddy * ddy >= MAP_DRAG_THRESHOLD_SQ {
                    self.lmb_dragged = true;
                    self.lmb_last = (x, y);
                    dx += ddx;
                    dy += ddy;
                    moved_from_lmb = true;
                    step_prev_norm = self.lmb_origin_norm;
                    self.lmb_last_norm = cur_norm;
                }
            } else {
                dx += x - self.lmb_last.0;
                dy += y - self.lmb_last.1;
                self.lmb_last = (x, y);
                moved_from_lmb = true;
                step_prev_norm = self.lmb_last_norm;
                self.lmb_last_norm = cur_norm;
            }
        }

        if self.mmb_down {
            if !self.mmb_dragged {
                let ddx = x - self.mmb_origin.0;
                let ddy = y - self.mmb_origin.1;
                if ddx * ddx + ddy * ddy >= MAP_DRAG_THRESHOLD_SQ {
                    self.mmb_dragged = true;
                    self.mmb_last = (x, y);
                    if !moved_from_lmb {
                        dx += ddx;
                        dy += ddy;
                        step_prev_norm = self.mmb_origin_norm;
                    }
                    self.mmb_last_norm = cur_norm;
                }
            } else {
                if !moved_from_lmb {
                    dx += x - self.mmb_last.0;
                    dy += y - self.mmb_last.1;
                    step_prev_norm = self.mmb_last_norm;
                }
                self.mmb_last = (x, y);
                self.mmb_last_norm = cur_norm;
            }
        }

        let now_dragging = self.lmb_dragged || self.mmb_dragged;
        (dx, dy, !was_dragging && now_dragging, step_prev_norm)
    }

    #[cfg(test)]
    fn on_mouse_move(&mut self, mode: UiMode, x: i32, y: i32) -> (i32, i32, bool) {
        let (dx, dy, started, _) =
            self.on_mouse_move_with_norm(mode, x, y, [0.5, 0.5]);
        (dx, dy, started)
    }

    fn on_lmb_up(&mut self, mode: UiMode, ctx: WheelStepCtx) -> bool {
        self.swallow_entry_lmb = false;
        let was_down = std::mem::replace(&mut self.lmb_down, false);
        let was_dragged = std::mem::replace(&mut self.lmb_dragged, false);
        if mode == UiMode::Map && was_down && !was_dragged {
            self.push_pulse(A, ctx);
        }
        was_dragged && !self.mmb_dragged
    }

    fn on_mmb_down_norm(&mut self, mode: UiMode, x: i32, y: i32, norm: [f32; 2]) {
        if mode != UiMode::Map {
            return;
        }
        self.mode = mode;
        if self.swallow_entry_mmb {
            return;
        }
        self.mmb_down = true;
        self.mmb_origin = (x, y);
        self.mmb_last = (x, y);
        self.mmb_origin_norm = norm;
        self.mmb_last_norm = norm;
        self.mmb_dragged = false;
    }

    #[cfg(test)]
    fn on_mmb_down(&mut self, mode: UiMode, x: i32, y: i32) {
        self.on_mmb_down_norm(mode, x, y, [0.5, 0.5]);
    }

    fn on_mmb_up(&mut self, mode: UiMode, ctx: WheelStepCtx) -> bool {
        self.swallow_entry_mmb = false;
        let was_down = std::mem::replace(&mut self.mmb_down, false);
        let was_dragged = std::mem::replace(&mut self.mmb_dragged, false);
        if mode == UiMode::Map && was_down && !was_dragged {
            self.push_pulse(X, ctx);
        }
        was_dragged && !self.lmb_dragged
    }

    fn on_rmb_down(&mut self, mode: UiMode, ctx: WheelStepCtx) {
        if mode == UiMode::None {
            return;
        }
        self.mode = mode;
        if self.swallow_entry_rmb {
            return;
        }
        self.rmb_down = true;
        self.push_pulse(B, ctx);
    }

    fn on_rmb_up(&mut self) {
        self.swallow_entry_rmb = false;
        self.rmb_down = false;
    }

    fn on_xbutton_down(&mut self, mode: UiMode, button: u16, ctx: WheelStepCtx) {
        if mode == UiMode::None {
            return;
        }
        self.mode = mode;
        match button {
            1 => {
                self.xb1_down = true;
                self.push_pulse(LEFT_SHOULDER, ctx);
            }
            2 => {
                self.xb2_down = true;
                self.push_pulse(RIGHT_SHOULDER, ctx);
            }
            _ => {}
        }
    }

    fn on_xbutton_up(&mut self, button: u16) {
        match button {
            1 => self.xb1_down = false,
            2 => self.xb2_down = false,
            _ => {}
        }
    }

    fn queue_wheel(&mut self, mode: UiMode, delta: i16, invert: bool) {
        if mode == UiMode::None || delta == 0 {
            return;
        }
        self.mode = mode;
        let signed = if invert {
            -i32::from(delta)
        } else {
            i32::from(delta)
        };
        self.wheel_rem += signed;
        let notches = self.wheel_rem / 120;
        if notches != 0 {
            self.wheel_rem %= 120;
            self.wheel_steps = (self.wheel_steps + notches).clamp(-16, 16);
        }
    }

    fn step(
        &mut self,
        mode: UiMode,
        ctx: WheelStepCtx,
        phys: PhysMouseButtons,
    ) -> (PadState, bool) {
        if mode == UiMode::None {
            let was_dragging = self.is_map_dragging();
            self.reset();
            return (PadState::default(), was_dragging);
        }
        let prev_dragging = self.is_map_dragging();
        if !phys.lmb {
            self.swallow_entry_lmb = false;
            self.lmb_down = false;
            self.lmb_dragged = false;
        }
        if !phys.rmb {
            self.swallow_entry_rmb = false;
            self.rmb_down = false;
        }
        if !phys.mmb {
            self.swallow_entry_mmb = false;
            self.mmb_down = false;
            self.mmb_dragged = false;
        }
        if !phys.xb1 {
            self.xb1_down = false;
        }
        if !phys.xb2 {
            self.xb2_down = false;
        }

        self.pulses.retain(|p| !ui_phase_ready(p.start_us, ctx));

        let mut buttons = self.pulses.iter().fold(0u32, |acc, p| acc | p.button);
        if mode == UiMode::Menu && self.lmb_down {
            buttons |= A;
        }
        if self.rmb_down {
            buttons |= B;
        }
        if self.xb1_down {
            buttons |= LEFT_SHOULDER;
        }
        if self.xb2_down {
            buttons |= RIGHT_SHOULDER;
        }

        let wheel_dir = match self.wheel_phase {
            UiWheelPhase::Idle => {
                if self.wheel_steps != 0 {
                    let positive = self.wheel_steps > 0;
                    self.wheel_steps += if positive { -1 } else { 1 };
                    self.wheel_phase = UiWheelPhase::Pulse {
                        positive,
                        start_us: ctx.now_us,
                        start_engine_ms: ctx.engine_time_ms,
                    };
                    Some(positive)
                } else {
                    None
                }
            }
            UiWheelPhase::Pulse {
                positive,
                start_us,
                ..
            } => {
                if ui_phase_ready(start_us, ctx) {
                    self.wheel_phase = UiWheelPhase::Gap {
                        positive,
                        start_us: ctx.now_us,
                        start_engine_ms: ctx.engine_time_ms,
                    };
                    None
                } else {
                    Some(positive)
                }
            }
            UiWheelPhase::Gap {
                start_us,
                ..
            } => {
                if ui_phase_ready(start_us, ctx) {
                    if self.wheel_steps != 0 {
                        let positive = self.wheel_steps > 0;
                        self.wheel_steps += if positive { -1 } else { 1 };
                        self.wheel_phase = UiWheelPhase::Pulse {
                            positive,
                            start_us: ctx.now_us,
                            start_engine_ms: ctx.engine_time_ms,
                        };
                        Some(positive)
                    } else {
                        self.wheel_phase = UiWheelPhase::Idle;
                        None
                    }
                } else {
                    None
                }
            }
        };

        let (mut left_trigger, mut right_trigger) = (0.0, 0.0);
        if let Some(positive) = wheel_dir {
            match mode {
                UiMode::Menu => {
                    buttons |= if positive { UP } else { DOWN };
                }
                UiMode::Map => {
                    if positive {
                        right_trigger = 1.0;
                    } else {
                        left_trigger = 1.0;
                    }
                }
                UiMode::None => {}
            }
        }

        let drag_ended = prev_dragging && !self.is_map_dragging();
        (
            PadState {
                buttons,
                left_trigger,
                right_trigger,
                ..Default::default()
            },
            drag_ended,
        )
    }
}

static UI_STATE: Mutex<UiState> = Mutex::new(UiState {
    mode: UiMode::None,
    swallow_entry_lmb: false,
    swallow_entry_rmb: false,
    swallow_entry_mmb: false,
    lmb_down: false,
    lmb_origin: (0, 0),
    lmb_last: (0, 0),
    lmb_origin_norm: [0.5, 0.5],
    lmb_last_norm: [0.5, 0.5],
    lmb_dragged: false,
    mmb_down: false,
    mmb_origin: (0, 0),
    mmb_last: (0, 0),
    mmb_origin_norm: [0.5, 0.5],
    mmb_last_norm: [0.5, 0.5],
    mmb_dragged: false,
    rmb_down: false,
    xb1_down: false,
    xb2_down: false,
    pulses: Vec::new(),
    wheel_rem: 0,
    wheel_steps: 0,
    wheel_phase: UiWheelPhase::Idle,
});

fn should_capture_mouse(enabled: bool, user_wants: bool, focused: bool, in_menu: bool) -> bool {
    enabled && user_wants && focused && !in_menu
}

fn swallow_on_capture(
    swallow_lmb_arg: bool,
    lmb_down: bool,
    rmb_down: bool,
    mmb_down: bool,
) -> (bool, bool, bool) {
    (swallow_lmb_arg || lmb_down, rmb_down, mmb_down)
}

fn map_drag_stick_fallback(dx: i32, dy: i32, sens: f32, invert: bool) -> (f32, f32) {
    if dx == 0 && dy == 0 {
        return (0.0, 0.0);
    }
    let sign = if invert { -1.0 } else { 1.0 };
    let scale = (sens * 0.025).clamp(0.01, 0.25);
    (
        (-(dx as f32) * sign * scale).clamp(-1.0, 1.0),
        ((dy as f32) * sign * scale).clamp(-1.0, 1.0),
    )
}

pub fn native_mouse_enabled() -> bool {
    *NATIVE_MOUSE_ON
}

pub fn menu_mouse_enabled() -> bool {
    native_mouse_enabled() && *MENU_MOUSE_ON
}

pub fn mouse_captured() -> bool {
    CAPTURED.load(Ordering::Relaxed)
}

pub fn mouse_sensitivity() -> f32 {
    f32::from_bits(MOUSE_SENS_BITS.load(Ordering::Relaxed))
}

pub fn wheel_sensitivity() -> f32 {
    f32::from_bits(WHEEL_SENS_BITS.load(Ordering::Relaxed))
}

pub fn map_drag_sensitivity() -> f32 {
    f32::from_bits(MAP_DRAG_SENS_BITS.load(Ordering::Relaxed))
}

pub fn mouse_invert_y() -> bool {
    *MOUSE_INVERT_Y
}

pub fn wheel_scroll_invert() -> bool {
    *WHEEL_SCROLL_INVERT
}

pub fn map_drag_invert() -> bool {
    *MAP_DRAG_INVERT
}

pub fn is_map_dragging() -> bool {
    lock(&UI_STATE).is_map_dragging()
}

pub fn is_ui_map_button_held() -> bool {
    lock(&UI_STATE).is_map_button_held()
}

pub fn ui_cursor_norm() -> [f32; 2] {
    [
        f32::from_bits(UI_CURSOR_NX_BITS.load(Ordering::Relaxed)),
        f32::from_bits(UI_CURSOR_NY_BITS.load(Ordering::Relaxed)),
    ]
}

pub fn map_mouse_cursor_active() -> bool {
    MAP_MOUSE_CURSOR_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_map_mouse_cursor_active(active: bool) {
    MAP_MOUSE_CURSOR_ACTIVE.store(active, Ordering::Relaxed);
}

fn raw_ui_norm(x: i32, y: i32, client_size: Option<(i32, i32)>) -> [f32; 2] {
    if let Some((w, h)) = client_size
        && w > 0
        && h > 0
    {
        [x as f32 / w as f32, y as f32 / h as f32]
    } else {
        ui_cursor_norm()
    }
}

fn update_ui_cursor(
    x: i32,
    y: i32,
    client_size: Option<(i32, i32)>,
    mark_moved: bool,
) -> [f32; 2] {
    let cur = if let Some((w, h)) = client_size
        && w > 0
        && h > 0
    {
        let nx = (x as f32 / w as f32).clamp(0.0, 1.0);
        let ny = (y as f32 / h as f32).clamp(0.0, 1.0);
        UI_CURSOR_NX_BITS.store(nx.to_bits(), Ordering::Relaxed);
        UI_CURSOR_NY_BITS.store(ny.to_bits(), Ordering::Relaxed);
        [nx, ny]
    } else {
        ui_cursor_norm()
    };
    if mark_moved {
        let mut last = lock(&LAST_CLIENT_XY);
        if *last != Some((x, y)) {
            *last = Some((x, y));
            MENU_HOVER_SEQ.fetch_add(1, Ordering::Release);
            MAP_CURSOR_SEQ.fetch_add(1, Ordering::Release);
        }
    }
    cur
}

pub fn refresh_ui_cursor(x: i32, y: i32, client_size: Option<(i32, i32)>) {
    let _ = update_ui_cursor(x, y, client_size, true);
}

fn take_menu_hover_cursor_seq_if_moved() -> Option<[f32; 2]> {
    let seq = MENU_HOVER_SEQ.load(Ordering::Acquire);
    let consumed = MENU_HOVER_CONSUMED_SEQ.load(Ordering::Relaxed);
    if seq == consumed {
        return None;
    }
    MENU_HOVER_CONSUMED_SEQ.store(seq, Ordering::Release);
    Some(ui_cursor_norm())
}

pub fn take_menu_hover_cursor_if_moved() -> Option<[f32; 2]> {
    if !menu_mouse_enabled() {
        return None;
    }
    take_menu_hover_cursor_seq_if_moved()
}

pub fn take_map_cursor_if_moved() -> Option<[f32; 2]> {
    if !menu_mouse_enabled() {
        return None;
    }
    let seq = MAP_CURSOR_SEQ.load(Ordering::Acquire);
    let consumed = MAP_CURSOR_CONSUMED_SEQ.load(Ordering::Relaxed);
    if seq == consumed {
        return None;
    }
    MAP_CURSOR_CONSUMED_SEQ.store(seq, Ordering::Release);
    Some(ui_cursor_norm())
}

pub fn take_map_zoom_wheel_delta() -> i32 {
    MAP_ZOOM_WHEEL_DELTA.swap(0, Ordering::AcqRel)
}

pub fn take_map_drag_step() -> Option<MapDragStep> {
    MAP_DRAG_DX.store(0, Ordering::Relaxed);
    MAP_DRAG_DY.store(0, Ordering::Relaxed);
    lock(&MAP_DRAG_STEP).take()
}

pub fn take_map_drag_delta() -> (i32, i32) {
    *lock(&MAP_DRAG_STEP) = None;
    (
        MAP_DRAG_DX.swap(0, Ordering::AcqRel),
        MAP_DRAG_DY.swap(0, Ordering::AcqRel),
    )
}

fn clear_map_inputs() {
    MAP_DRAG_DX.store(0, Ordering::Relaxed);
    MAP_DRAG_DY.store(0, Ordering::Relaxed);
    MAP_ZOOM_WHEEL_DELTA.store(0, Ordering::Relaxed);
    *lock(&MAP_DRAG_STEP) = None;
}

pub fn adjust_mouse_sensitivity(factor: f32) -> f32 {
    let current = mouse_sensitivity();
    let next = (current * factor).clamp(MIN_MOUSE_SENS, MAX_MOUSE_SENS);
    MOUSE_SENS_BITS.store(next.to_bits(), Ordering::Relaxed);
    tracing::info!(sensitivity = format_args!("{next:.5}"), "native mouse sensitivity updated");
    next
}

fn overlay_mouse_mapping(
    seat: VehicleSeat,
    wheel_active: bool,
    lmb: bool,
    rmb: bool,
    mmb: bool,
) -> (u32, f32, f32) {
    let mmb_btn = if mmb { RIGHT_STICK } else { 0 };
    if seat == VehicleSeat::Driver {
        if wheel_active {
            (mmb_btn, 0.0, 0.0)
        } else {
            let mut buttons = mmb_btn;
            if rmb {
                buttons |= LEFT_SHOULDER;
            }
            if lmb {
                buttons |= RIGHT_SHOULDER;
            }
            (buttons, 0.0, 0.0)
        }
    } else {
        (
            mmb_btn,
            if rmb { 1.0 } else { 0.0 },
            if lmb { 1.0 } else { 0.0 },
        )
    }
}

fn ui_phase_ready(start_us: u64, ctx: WheelStepCtx) -> bool {
    let elapsed_us = ctx.now_us.saturating_sub(start_us);
    if elapsed_us >= UI_PHASE_FALLBACK_US {
        return true;
    }
    elapsed_us >= UI_PHASE_MIN_US && ctx.pad_delivered_ts >= start_us
}

fn phase_ready(
    start_us: u64,
    start_engine_ms: Option<u32>,
    ctx: WheelStepCtx,
    min_with_engine_us: u64,
    fallback_us: u64,
) -> bool {
    let elapsed_us = ctx.now_us.saturating_sub(start_us);
    if elapsed_us >= WHEEL_STALL_CAP_US {
        return true;
    }
    match (start_engine_ms, ctx.engine_time_ms) {
        (Some(start_ms), Some(cur_ms)) => {
            elapsed_us >= min_with_engine_us
                && cur_ms != start_ms
                && ctx.pad_delivered_ts >= start_us
        }
        _ => elapsed_us >= fallback_us,
    }
}

fn trigger_override(rt: bool, value: f32) -> (Option<f32>, Option<f32>) {
    if rt {
        (None, Some(value))
    } else {
        (Some(value), None)
    }
}

fn step_radial_wheel(
    ws: &mut WheelState,
    wheel_active: bool,
    dx: i32,
    dy: i32,
    sens: f32,
    ctx: WheelStepCtx,
) -> RadialWheelOut {
    if !wheel_active {
        *ws = WheelState::default();
        return RadialWheelOut::default();
    }
    let (rx, ry) = if !ws.cursor_initialized {
        ws.active = true;
        ws.cursor_initialized = true;
        ws.cx = 0.0;
        ws.cy = 0.0;
        (0.0, 0.0)
    } else {
        ws.cx += (dx as f32) * sens;
        ws.cy += -(dy as f32) * sens;
        let r = ws.cx.hypot(ws.cy);
        if r > 1.0 {
            ws.cx /= r;
            ws.cy /= r;
        }
        let r = ws.cx.hypot(ws.cy);
        if r < WHEEL_DEADZONE {
            (0.0, 0.0)
        } else {
            let out = r.clamp(WHEEL_MIN_DEFLECTION, 1.0);
            (ws.cx / r * out, ws.cy / r * out)
        }
    };

    let begin_notch = |rt: bool, already_zero: bool| -> (WheelPhase, (Option<f32>, Option<f32>)) {
        let trigger_down = if already_zero {
            false
        } else if rt {
            ctx.base_rt >= 0.5
        } else {
            ctx.base_lt >= 0.5
        };
        if trigger_down {
            (
                WheelPhase::PreRelease {
                    rt,
                    start_us: ctx.now_us,
                    start_engine_ms: ctx.engine_time_ms,
                },
                trigger_override(rt, 0.0),
            )
        } else {
            (
                WheelPhase::Pulse {
                    rt,
                    start_us: ctx.now_us,
                    start_engine_ms: ctx.engine_time_ms,
                },
                trigger_override(rt, 1.0),
            )
        }
    };

    let (lt_override, rt_override) = match ws.phase {
        WheelPhase::Idle => {
            if ws.scroll_steps != 0 {
                let rt = ws.scroll_steps < 0;
                if rt {
                    ws.scroll_steps += 1;
                } else {
                    ws.scroll_steps -= 1;
                }
                let (next_phase, ov) = begin_notch(rt, false);
                ws.phase = next_phase;
                ov
            } else {
                (None, None)
            }
        }
        WheelPhase::PreRelease {
            rt,
            start_us,
            start_engine_ms,
        } => {
            if phase_ready(start_us, start_engine_ms, ctx, 0, WHEEL_MIN_PHASE_US) {
                ws.phase = WheelPhase::Pulse {
                    rt,
                    start_us: ctx.now_us,
                    start_engine_ms: ctx.engine_time_ms,
                };
                trigger_override(rt, 1.0)
            } else {
                trigger_override(rt, 0.0)
            }
        }
        WheelPhase::Pulse {
            rt,
            start_us,
            start_engine_ms,
        } => {
            if phase_ready(
                start_us,
                start_engine_ms,
                ctx,
                WHEEL_MIN_PHASE_US,
                WHEEL_MIN_PHASE_US,
            ) {
                ws.phase = WheelPhase::Gap {
                    rt,
                    start_us: ctx.now_us,
                    start_engine_ms: ctx.engine_time_ms,
                };
                trigger_override(rt, 0.0)
            } else {
                trigger_override(rt, 1.0)
            }
        }
        WheelPhase::Gap {
            rt,
            start_us,
            start_engine_ms,
        } => {
            if phase_ready(
                start_us,
                start_engine_ms,
                ctx,
                WHEEL_MIN_PHASE_US,
                WHEEL_MIN_PHASE_US,
            ) {
                if ws.scroll_steps != 0 {
                    let next_rt = ws.scroll_steps < 0;
                    if next_rt {
                        ws.scroll_steps += 1;
                    } else {
                        ws.scroll_steps -= 1;
                    }
                    let (next_phase, ov) = begin_notch(next_rt, next_rt == rt);
                    ws.phase = next_phase;
                    ov
                } else {
                    ws.phase = WheelPhase::Idle;
                    (None, None)
                }
            } else {
                trigger_override(rt, 0.0)
            }
        }
    };

    RadialWheelOut {
        right_x: rx,
        right_y: ry,
        lt_override,
        rt_override,
    }
}

fn queue_wheel_scroll(ws: &mut WheelState, delta: i16, invert: bool) {
    if !ws.active || delta == 0 {
        return;
    }
    let signed = if invert {
        -i32::from(delta)
    } else {
        i32::from(delta)
    };
    ws.wheel_rem += signed;
    let notches = ws.wheel_rem / 120;
    if notches != 0 {
        ws.wheel_rem %= 120;
        ws.scroll_steps = (ws.scroll_steps + notches).clamp(-6, 6);
    }
}

pub fn on_mouse_wheel(delta: i16) {
    #[cfg(windows)]
    let radial = mousehook::is_radial_wheel_active();
    #[cfg(not(windows))]
    let radial = false;
    if !mouse_captured() || !radial {
        return;
    }
    let mut ws = lock(&WHEEL_STATE);
    if !ws.active {
        ws.active = true;
    }
    queue_wheel_scroll(&mut ws, delta, wheel_scroll_invert());
}

/// Drains `(dx, dy)` mouse counts once per frame tick while still sharing the
/// exact same frame delta if a second blending camera reads a different
/// `LookInputBlock` within 1.5 ms.
pub fn take_mouse_delta_for_block(block_addr: usize) -> (i32, i32) {
    take_mouse_delta_at(block_addr, now())
}

fn take_mouse_delta_at(block_addr: usize, now_us: u64) -> (i32, i32) {
    if !mouse_captured() {
        RAW_DX.store(0, Ordering::Relaxed);
        RAW_DY.store(0, Ordering::Relaxed);
        return (0, 0);
    }
    #[cfg(windows)]
    if mousehook::is_radial_wheel_active() {
        return (0, 0);
    }
    {
        let mut ws = lock(&WHEEL_STATE);
        if ws.active {
            *ws = WheelState::default();
            RAW_DX.store(0, Ordering::Relaxed);
            RAW_DY.store(0, Ordering::Relaxed);
            *lock(&BLEND_LATCH) = (0, 0, 0, 0);
            return (0, 0);
        }
    }
    let mut latch = lock(&BLEND_LATCH);
    let (last_block, last_us, last_dx, last_dy) = *latch;
    if block_addr != 0
        && last_block != 0
        && block_addr != last_block
        && now_us.saturating_sub(last_us) < 1_500
    {
        return (last_dx, last_dy);
    }
    let dx = RAW_DX.swap(0, Ordering::AcqRel);
    let dy = RAW_DY.swap(0, Ordering::AcqRel);
    *latch = (block_addr, now_us, dx, dy);
    (dx, dy)
}

#[cfg(windows)]
pub fn register_raw_mouse(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::Input::{RAWINPUTDEVICE, RegisterRawInputDevices};
    if !native_mouse_enabled() || hwnd.is_null() {
        return;
    }
    GAME_HWND.store(hwnd as usize, Ordering::Relaxed);
    let rid = RAWINPUTDEVICE {
        usUsagePage: 0x01,
        usUsage: 0x02,
        dwFlags: 0,
        hwndTarget: hwnd,
    };
    // SAFETY: valid single RAWINPUTDEVICE entry pointing to `hwnd`.
    let ok = unsafe { RegisterRawInputDevices(&rid, 1, size_of::<RAWINPUTDEVICE>() as u32) };
    if ok == 0 {
        tracing::warn!(
            error = %std::io::Error::last_os_error(),
            "RegisterRawInputDevices(mouse) failed"
        );
    } else {
        tracing::info!("registered raw mouse input on title window");
    }
}

#[cfg(windows)]
fn notify_window_cursor(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        HTCLIENT, PostMessageW, WM_MOUSEMOVE, WM_SETCURSOR,
    };
    if hwnd.is_null() {
        return;
    }
    // SAFETY: triggers the title window thread to re-run `WM_SETCURSOR` immediately.
    unsafe {
        let _ = PostMessageW(
            hwnd,
            WM_SETCURSOR,
            hwnd as usize,
            (HTCLIENT as isize) | ((WM_MOUSEMOVE as isize) << 16),
        );
    }
}

#[cfg(windows)]
pub fn refresh_cursor_clip(hwnd: windows_sys::Win32::Foundation::HWND) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::WindowsAndMessaging::{ClipCursor, GetClientRect};
    if !mouse_captured() || hwnd.is_null() {
        return;
    }
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a live title window handle.
    if unsafe { GetClientRect(hwnd, &mut rect) } == 0 {
        return;
    }
    let mut tl = POINT {
        x: rect.left,
        y: rect.top,
    };
    let mut br = POINT {
        x: rect.right,
        y: rect.bottom,
    };
    // SAFETY: valid window and POINT outputs.
    unsafe {
        if ClientToScreen(hwnd, &mut tl) == 0 || ClientToScreen(hwnd, &mut br) == 0 {
            return;
        }
    }
    if br.x - tl.x > 4 && br.y - tl.y > 4 {
        tl.x += 1;
        tl.y += 1;
        br.x -= 1;
        br.y -= 1;
    }
    let clip = RECT {
        left: tl.x,
        top: tl.y,
        right: br.x,
        bottom: br.y,
    };
    // SAFETY: valid screen rectangle.
    unsafe { ClipCursor(&clip) };
}

#[cfg(windows)]
fn current_ui_mode() -> UiMode {
    let f1_open = tidewalk_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
    resolve_ui_mode(
        f1_open,
        menu_mouse_enabled(),
        mousehook::is_map_active(),
        mousehook::is_menu_or_paused(),
    )
}

#[cfg(windows)]
fn ui_step_ctx() -> WheelStepCtx {
    WheelStepCtx {
        now_us: now(),
        engine_time_ms: mousehook::engine_time_ms(),
        pad_delivered_ts: PAD_DELIVERED_TS.load(Ordering::Relaxed),
        base_lt: 0.0,
        base_rt: 0.0,
    }
}

#[cfg(windows)]
pub fn on_ui_mouse_wheel(delta: i16) {
    let mode = current_ui_mode();
    if mode == UiMode::None || delta == 0 {
        return;
    }
    if mode == UiMode::Map && mousehook::map_zoom_hook_active() {
        MAP_MOUSE_CURSOR_ACTIVE.store(true, Ordering::Relaxed);
        let signed = if wheel_scroll_invert() {
            -i32::from(delta)
        } else {
            i32::from(delta)
        };
        MAP_ZOOM_WHEEL_DELTA.fetch_add(signed, Ordering::Relaxed);
        return;
    }
    lock(&UI_STATE).queue_wheel(mode, delta, wheel_scroll_invert());
}

#[cfg(windows)]
pub fn on_ui_mouse_move(
    hwnd: windows_sys::Win32::Foundation::HWND,
    x: i32,
    y: i32,
    client_size: Option<(i32, i32)>,
) {
    let mode = current_ui_mode();
    if mode == UiMode::None {
        return;
    }
    let raw_norm = raw_ui_norm(x, y, client_size);
    let _ = update_ui_cursor(x, y, client_size, true);
    if mode != UiMode::Map {
        return;
    }
    MAP_MOUSE_CURSOR_ACTIVE.store(true, Ordering::Relaxed);
    let (dx, dy, drag_started, step_prev_norm) =
        lock(&UI_STATE).on_mouse_move_with_norm(mode, x, y, raw_norm);
    if dx != 0 {
        MAP_DRAG_DX.fetch_add(dx, Ordering::Relaxed);
    }
    if dy != 0 {
        MAP_DRAG_DY.fetch_add(dy, Ordering::Relaxed);
    }
    if dx != 0 || dy != 0 {
        let mut step = lock(&MAP_DRAG_STEP);
        match *step {
            Some(ref mut s) => {
                s.cur_norm = raw_norm;
                s.dx_px = s.dx_px.saturating_add(dx);
                s.dy_px = s.dy_px.saturating_add(dy);
            }
            None => {
                *step = Some(MapDragStep {
                    prev_norm: step_prev_norm,
                    cur_norm: raw_norm,
                    dx_px: dx,
                    dy_px: dy,
                });
            }
        }
    }
    if drag_started {
        notify_window_cursor(hwnd);
    }
}

#[cfg(windows)]
pub fn on_ui_rbutton_down(
    _hwnd: windows_sys::Win32::Foundation::HWND,
    x: i32,
    y: i32,
    client_size: Option<(i32, i32)>,
) {
    let mode = current_ui_mode();
    if mode == UiMode::None {
        return;
    }
    if mode == UiMode::Map {
        MAP_MOUSE_CURSOR_ACTIVE.store(true, Ordering::Relaxed);
    }
    let _ = update_ui_cursor(x, y, client_size, true);
    let ctx = ui_step_ctx();
    lock(&UI_STATE).on_rmb_down(mode, ctx);
}

#[cfg(windows)]
pub fn on_ui_mbutton_down(
    _hwnd: windows_sys::Win32::Foundation::HWND,
    x: i32,
    y: i32,
    client_size: Option<(i32, i32)>,
) {
    let mode = current_ui_mode();
    if mode != UiMode::Map {
        return;
    }
    MAP_MOUSE_CURSOR_ACTIVE.store(true, Ordering::Relaxed);
    let raw_norm = raw_ui_norm(x, y, client_size);
    let _ = update_ui_cursor(x, y, client_size, true);
    lock(&UI_STATE).on_mmb_down_norm(mode, x, y, raw_norm);
}

#[cfg(windows)]
pub fn on_ui_xbutton_down(button: u16) {
    let mode = current_ui_mode();
    if mode == UiMode::None {
        return;
    }
    let ctx = ui_step_ctx();
    lock(&UI_STATE).on_xbutton_down(mode, button, ctx);
}

#[cfg(windows)]
pub fn on_ui_xbutton_up(button: u16) {
    lock(&UI_STATE).on_xbutton_up(button);
}

#[cfg(windows)]
pub fn apply_effective_capture(
    hwnd: windows_sys::Win32::Foundation::HWND,
    capture: bool,
    swallow_lmb: bool,
) {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::ClipCursor;
    let capture = capture && native_mouse_enabled();
    let prev = CAPTURED.swap(capture, Ordering::SeqCst);
    if prev == capture {
        return;
    }
    RAW_DX.store(0, Ordering::Relaxed);
    RAW_DY.store(0, Ordering::Relaxed);
    clear_map_inputs();
    let target_hwnd = if !hwnd.is_null() {
        GAME_HWND.store(hwnd as usize, Ordering::Relaxed);
        hwnd
    } else {
        GAME_HWND.load(Ordering::Relaxed) as windows_sys::Win32::Foundation::HWND
    };
    if capture {
        // SAFETY: plain virtual key queries so exiting Map/Menu or clicking in cannot misfire.
        let (lmb_down, rmb_down, mmb_down) = unsafe {
            (
                GetAsyncKeyState(i32::from(VK_LBUTTON)) < 0,
                GetAsyncKeyState(i32::from(VK_RBUTTON)) < 0,
                GetAsyncKeyState(i32::from(VK_MBUTTON)) < 0,
            )
        };
        let (sw_lmb, sw_rmb, sw_mmb) =
            swallow_on_capture(swallow_lmb, lmb_down, rmb_down, mmb_down);
        SWALLOW_LMB.store(sw_lmb, Ordering::Relaxed);
        SWALLOW_RMB.store(sw_rmb, Ordering::Relaxed);
        SWALLOW_MMB.store(sw_mmb, Ordering::Relaxed);
        lock(&UI_STATE).reset();
        refresh_cursor_clip(target_hwnd);
        notify_window_cursor(target_hwnd);
        tracing::info!("native mouse capture ACTIVE");
    } else {
        SWALLOW_LMB.store(false, Ordering::Relaxed);
        SWALLOW_RMB.store(false, Ordering::Relaxed);
        SWALLOW_MMB.store(false, Ordering::Relaxed);
        *lock(&WHEEL_STATE) = WheelState::default();
        lock(&UI_STATE).reset();
        // SAFETY: releases desktop cursor clip immediately.
        unsafe { ClipCursor(std::ptr::null()) };
        notify_window_cursor(target_hwnd);
        tracing::info!("native mouse capture RELEASED");
    }
}

#[cfg(windows)]
pub fn on_client_lbutton_down(
    hwnd: windows_sys::Win32::Foundation::HWND,
    x: i32,
    y: i32,
    client_size: Option<(i32, i32)>,
) -> bool {
    if !native_mouse_enabled() {
        return false;
    }
    if !hwnd.is_null() {
        GAME_HWND.store(hwnd as usize, Ordering::Relaxed);
    }
    USER_WANT_CAPTURE.store(true, Ordering::SeqCst);
    if mousehook::is_menu_or_paused() {
        apply_effective_capture(hwnd, false, false);
        let raw_norm = raw_ui_norm(x, y, client_size);
        let _ = update_ui_cursor(x, y, client_size, true);
        let mode = current_ui_mode();
        if mode == UiMode::Map {
            MAP_MOUSE_CURSOR_ACTIVE.store(true, Ordering::Relaxed);
        }
        if mode != UiMode::None {
            let ctx = ui_step_ctx();
            lock(&UI_STATE).on_lmb_down_norm(mode, x, y, raw_norm, ctx);
        }
        return false;
    }
    if !mouse_captured() {
        apply_effective_capture(hwnd, true, true);
        return true;
    }
    false
}

#[cfg(windows)]
pub fn toggle_user_mouse_capture(hwnd: windows_sys::Win32::Foundation::HWND) {
    if !native_mouse_enabled() {
        return;
    }
    let next = !USER_WANT_CAPTURE.load(Ordering::SeqCst);
    USER_WANT_CAPTURE.store(next, Ordering::SeqCst);
    let in_menu = mousehook::is_menu_or_paused();
    apply_effective_capture(hwnd, should_capture_mouse(true, next, true, in_menu), false);
    tracing::info!(user_enabled = next, in_menu, "native mouse F9 toggle");
}

#[cfg(windows)]
pub fn on_window_unfocused(destroyed_hwnd: windows_sys::Win32::Foundation::HWND) {
    if !destroyed_hwnd.is_null() {
        let _ = GAME_HWND.compare_exchange(
            destroyed_hwnd as usize,
            0,
            Ordering::SeqCst,
            Ordering::Relaxed,
        );
    }
    MAP_MOUSE_CURSOR_ACTIVE.store(false, Ordering::Relaxed);
    clear_map_inputs();
    lock(&UI_STATE).reset();
    apply_effective_capture(std::ptr::null_mut(), false, false);
}

#[cfg(windows)]
pub fn on_lbutton_up(hwnd: windows_sys::Win32::Foundation::HWND) {
    SWALLOW_LMB.store(false, Ordering::Relaxed);
    let mode = current_ui_mode();
    let ctx = ui_step_ctx();
    let drag_ended = lock(&UI_STATE).on_lmb_up(mode, ctx);
    if drag_ended && !hwnd.is_null() {
        notify_window_cursor(hwnd);
    }
}

#[cfg(windows)]
pub fn on_rbutton_up() {
    SWALLOW_RMB.store(false, Ordering::Relaxed);
    lock(&UI_STATE).on_rmb_up();
}

#[cfg(windows)]
pub fn on_mbutton_up(hwnd: windows_sys::Win32::Foundation::HWND) {
    SWALLOW_MMB.store(false, Ordering::Relaxed);
    let mode = current_ui_mode();
    let ctx = ui_step_ctx();
    let drag_ended = lock(&UI_STATE).on_mmb_up(mode, ctx);
    if drag_ended && !hwnd.is_null() {
        notify_window_cursor(hwnd);
    }
}

#[cfg(windows)]
pub fn on_raw_input(hwnd: windows_sys::Win32::Foundation::HWND, lparam: isize) {
    use windows_sys::Win32::Foundation::{POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::{
        GetRawInputData, HRAWINPUT, MOUSE_MOVE_ABSOLUTE, RAWINPUT, RAWINPUTHEADER, RID_INPUT,
        RIM_TYPEMOUSE,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, GetCursorPos, SetCursorPos};
    if !mouse_captured() {
        return;
    }
    let mut buf = [0u64; 8];
    let mut size = size_of_val(&buf) as u32;
    let handle = lparam as HRAWINPUT;
    // SAFETY: stack buffer large enough for standard `RAWINPUT` (48 bytes on x64).
    let read = unsafe {
        GetRawInputData(
            handle,
            RID_INPUT,
            buf.as_mut_ptr().cast(),
            &mut size,
            size_of::<RAWINPUTHEADER>() as u32,
        )
    };
    if read == u32::MAX || (read as usize) < size_of::<RAWINPUTHEADER>() {
        return;
    }
    // SAFETY: `buf` is 8-byte aligned and contains at least `RAWINPUTHEADER`.
    let raw = unsafe { &*(buf.as_ptr() as *const RAWINPUT) };
    if raw.header.dwType != RIM_TYPEMOUSE {
        return;
    }
    // SAFETY: `dwType == RIM_TYPEMOUSE`.
    let mouse = unsafe { &raw.data.mouse };
    if (mouse.usFlags & MOUSE_MOVE_ABSOLUTE) == 0 {
        RAW_DX.fetch_add(mouse.lLastX, Ordering::Relaxed);
        RAW_DY.fetch_add(mouse.lLastY, Ordering::Relaxed);
    } else if !hwnd.is_null() {
        let mut rect = RECT::default();
        let mut cur = POINT::default();
        // SAFETY: queries window center and cursor screen position for absolute-pointer fallback.
        unsafe {
            if GetClientRect(hwnd, &mut rect) != 0 && GetCursorPos(&mut cur) != 0 {
                let mut center = POINT {
                    x: (rect.right - rect.left) / 2,
                    y: (rect.bottom - rect.top) / 2,
                };
                if ClientToScreen(hwnd, &mut center) != 0 {
                    RAW_DX.fetch_add(cur.x - center.x, Ordering::Relaxed);
                    RAW_DY.fetch_add(cur.y - center.y, Ordering::Relaxed);
                    SetCursorPos(center.x, center.y);
                }
            }
        }
    }
}

/// `fallback_pad` with the modifier keys off the pad while driving.
fn fallback_for_seat(keys: &[KeyState], seat: VehicleSeat) -> PadState {
    fallback_pad(keys, seat == VehicleSeat::Driver)
}

fn effective_base_triggers(
    one_pad: bool,
    pads: &[Option<PadState>; PADS],
    keys: &[KeyState],
    seat: VehicleSeat,
    overlay_lt: f32,
    overlay_rt: f32,
) -> (f32, f32) {
    let base = if one_pad {
        pads.iter()
            .flatten()
            .fold(fallback_for_seat(keys, seat), |a, b| merged(a, *b))
    } else if let Some(first_pad) = pads.iter().flatten().next().copied() {
        first_pad
    } else {
        fallback_for_seat(keys, seat)
    };
    (
        base.left_trigger.max(overlay_lt),
        base.right_trigger.max(overlay_rt),
    )
}

/// The native path's pad state for one poll (`focused`: the title's window, if it has focus).
pub(super) fn extra(focused: Option<HWND>, pads: &[Option<PadState>; PADS], keys: &[KeyState]) -> PadExtra {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{VK_XBUTTON1, VK_XBUTTON2};

    let f1_open = tidewalk_gpu::SETTINGS_MENU_OPEN.load(std::sync::atomic::Ordering::Relaxed);
    let prev_f1_open = WAS_MENU_OPEN.swap(f1_open, Ordering::Relaxed);
    if f1_open || prev_f1_open {
        mousehook::sync_vehicle_auto_center_from_env();
    }
    if let Some(hwnd) = focused {
        GAME_HWND.store(hwnd as usize, Ordering::Relaxed);
    }
    let map_active = mousehook::is_map_active();
    let in_menu = mousehook::is_menu_or_paused();
    let want = should_capture_mouse(
        native_mouse_enabled(),
        USER_WANT_CAPTURE.load(Ordering::Relaxed),
        focused.is_some(),
        in_menu,
    );
    apply_effective_capture(focused.unwrap_or(std::ptr::null_mut()), want, false);
    let seat = mousehook::vehicle_seat();
    let no_modifiers = seat == VehicleSeat::Driver;
    let wheel_active = mousehook::is_radial_wheel_active();
    let mode = resolve_input_mode(
        f1_open,
        map_active,
        in_menu,
        wheel_active,
        mouse_captured(),
    );

    // SAFETY: plain async key state queries for button release / entry-exit swallow.
    let (phys_lmb, phys_rmb, phys_mmb, phys_xb1, phys_xb2) = unsafe {
        (
            GetAsyncKeyState(i32::from(VK_LBUTTON)) < 0,
            GetAsyncKeyState(i32::from(VK_RBUTTON)) < 0,
            GetAsyncKeyState(i32::from(VK_MBUTTON)) < 0,
            GetAsyncKeyState(i32::from(VK_XBUTTON1)) < 0,
            GetAsyncKeyState(i32::from(VK_XBUTTON2)) < 0,
        )
    };

    let ui_mode = if focused.is_some() {
        resolve_ui_mode(f1_open, menu_mouse_enabled(), map_active, in_menu)
    } else {
        UiMode::None
    };
    let ui_ctx = ui_step_ctx();
    let (ui_pad, drag_ended) = {
        let mut ui = lock(&UI_STATE);
        let transition_drag_ended =
            ui.sync_mode(ui_mode, phys_lmb, phys_rmb, phys_mmb);
        if ui_mode != UiMode::Map {
            set_map_mouse_cursor_active(false);
        }
        if transition_drag_ended || ui_mode != UiMode::Map {
            clear_map_inputs();
        }
        let (pad, step_drag_ended) = ui.step(
            ui_mode,
            ui_ctx,
            PhysMouseButtons {
                lmb: phys_lmb,
                rmb: phys_rmb,
                mmb: phys_mmb,
                xb1: phys_xb1,
                xb2: phys_xb2,
            },
        );
        (pad, transition_drag_ended || step_drag_ended)
    };
    if drag_ended && let Some(hwnd) = focused {
        notify_window_cursor(hwnd);
    }

    match mode {
        InputMode::F1Menu | InputMode::Idle => {
            clear_map_inputs();
            PadExtra {
                no_modifiers,
                ..Default::default()
            }
        }
        InputMode::Map => {
            let mut pad = ui_pad;
            if !mousehook::map_drag_hook_active() {
                let (dx, dy) = take_map_drag_delta();
                let (lx, ly) = map_drag_stick_fallback(
                    dx,
                    dy,
                    map_drag_sensitivity(),
                    map_drag_invert(),
                );
                pad.left_x = lx;
                pad.left_y = ly;
            }
            PadExtra {
                pad,
                no_modifiers,
                ..Default::default()
            }
        }
        InputMode::Menu => {
            clear_map_inputs();
            PadExtra {
                pad: ui_pad,
                no_modifiers,
                ..Default::default()
            }
        }
        InputMode::RadialWheel | InputMode::Gameplay => {
            clear_map_inputs();
            if !phys_lmb {
                SWALLOW_LMB.store(false, Ordering::Relaxed);
            }
            if !phys_rmb {
                SWALLOW_RMB.store(false, Ordering::Relaxed);
            }
            if !phys_mmb {
                SWALLOW_MMB.store(false, Ordering::Relaxed);
            }
            let lmb = phys_lmb && !SWALLOW_LMB.load(Ordering::Relaxed);
            let rmb = phys_rmb && !SWALLOW_RMB.load(Ordering::Relaxed);
            let mmb = phys_mmb && !SWALLOW_MMB.load(Ordering::Relaxed);
            let (buttons, left_trigger, right_trigger) =
                overlay_mouse_mapping(seat, wheel_active, lmb, rmb, mmb);

            let wheel = {
                let mut ws = lock(&WHEEL_STATE);
                if wheel_active || ws.active {
                    let dx = RAW_DX.swap(0, Ordering::AcqRel);
                    let dy = RAW_DY.swap(0, Ordering::AcqRel);
                    *lock(&BLEND_LATCH) = (0, 0, 0, 0);
                    let (base_lt, base_rt) = effective_base_triggers(
                        one_pad(),
                        pads,
                        keys,
                        seat,
                        left_trigger,
                        right_trigger,
                    );
                    let ctx = WheelStepCtx {
                        now_us: now(),
                        engine_time_ms: mousehook::engine_time_ms(),
                        pad_delivered_ts: PAD_DELIVERED_TS.load(Ordering::Relaxed),
                        base_lt,
                        base_rt,
                    };
                    step_radial_wheel(
                        &mut ws,
                        wheel_active,
                        dx,
                        dy,
                        wheel_sensitivity(),
                        ctx,
                    )
                } else {
                    RadialWheelOut::default()
                }
            };
            PadExtra {
                pad: PadState {
                    buttons,
                    left_trigger,
                    right_trigger,
                    right_x: wheel.right_x,
                    right_y: wheel.right_y,
                    ..Default::default()
                },
                lt_override: wheel.lt_override,
                rt_override: wheel.rt_override,
                no_modifiers,
            }
        }
    }
}

/// Whether this path has the pointer: the plain sampler and its cursor handling stand aside.
pub fn taken() -> bool {
    native_mouse_enabled()
}

/// The title's window exists.
pub fn attach(hwnd: HWND) {
    register_raw_mouse(hwnd);
}

/// The window lost focus or is gone (null: the title's window, whichever).
pub fn detach(hwnd: HWND) {
    on_window_unfocused(hwnd);
}

/// The window moved or changed size.
pub fn window_changed(hwnd: HWND) {
    refresh_cursor_clip(hwnd);
}

/// A button of the map or a menu is held by this path.
pub fn held() -> bool {
    is_ui_map_button_held()
}

/// A window message of the pointer, as the window procedure gets it; `Some`: handled, and the
/// result is the procedure's.
pub fn message(hwnd: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> Option<LRESULT> {
    use crate::modules::lifecycle::{client_size, client_xy, wheel_client_xy};
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::SetCapture;
    use windows_sys::Win32::UI::WindowsAndMessaging as wm;
    let f1_open = tidewalk_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed);
    match message {
        wm::WM_SETCURSOR if native_mouse_enabled() && (lparam & 0xffff) == wm::HTCLIENT as isize => {
            // SAFETY: hides cursor during live gameplay capture; shows four-way drag
            // cursor while panning the Map, and standard arrow otherwise.
            unsafe {
                if mouse_captured() {
                    wm::SetCursor(std::ptr::null_mut());
                } else if !f1_open && is_map_dragging() {
                    wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_SIZEALL));
                } else {
                    wm::SetCursor(wm::LoadCursorW(std::ptr::null_mut(), wm::IDC_ARROW));
                }
            }
            Some(1)
        }
        wm::WM_INPUT if mouse_captured() => {
            on_raw_input(hwnd, lparam);
            Some(0)
        }
        wm::WM_MOUSEMOVE if !f1_open => {
            let (x, y) = client_xy(lparam);
            on_ui_mouse_move(hwnd, x, y, client_size(hwnd));
            None
        }
        wm::WM_LBUTTONDOWN if !f1_open => {
            let (x, y) = client_xy(lparam);
            let size = client_size(hwnd);
            if on_client_lbutton_down(hwnd, x, y, size) {
                return Some(0);
            }
            if mousehook::is_map_active() && menu_mouse_enabled() {
                // SAFETY: holds drag mouse events if the cursor leaves client bounds.
                unsafe { SetCapture(hwnd) };
            }
            None
        }
        wm::WM_LBUTTONUP => {
            on_lbutton_up(hwnd);
            None
        }
        wm::WM_RBUTTONDOWN if !f1_open => {
            let (x, y) = client_xy(lparam);
            on_ui_rbutton_down(hwnd, x, y, client_size(hwnd));
            None
        }
        wm::WM_RBUTTONUP => {
            on_rbutton_up();
            None
        }
        wm::WM_MBUTTONDOWN if !f1_open => {
            let (x, y) = client_xy(lparam);
            on_ui_mbutton_down(hwnd, x, y, client_size(hwnd));
            if mousehook::is_map_active() && menu_mouse_enabled() {
                // SAFETY: holds drag mouse events if the cursor leaves client bounds.
                unsafe { SetCapture(hwnd) };
            }
            None
        }
        wm::WM_MBUTTONUP => {
            on_mbutton_up(hwnd);
            None
        }
        wm::WM_XBUTTONDOWN if !f1_open => {
            on_ui_xbutton_down(((wparam >> 16) & 0xffff) as u16);
            None
        }
        wm::WM_XBUTTONUP => {
            on_ui_xbutton_up(((wparam >> 16) & 0xffff) as u16);
            None
        }
        wm::WM_MOUSEWHEEL if !f1_open => {
            let delta = ((wparam >> 16) as u16) as i16;
            if mouse_captured() {
                on_mouse_wheel(delta);
                Some(0)
            } else if mousehook::is_menu_or_paused() && menu_mouse_enabled() {
                if let Some((x, y)) = wheel_client_xy(hwnd) {
                    refresh_ui_cursor(x, y, client_size(hwnd));
                }
                on_ui_mouse_wheel(delta);
                Some(0)
            } else {
                None
            }
        }
        wm::WM_KEYDOWN if (lparam & (1 << 30)) == 0 && !f1_open => match wparam as u32 {
            0x77 if native_mouse_enabled() => {
                // VK_F8 toggles vehicle camera auto-center bypass
                mousehook::toggle_vehicle_auto_center();
                Some(0)
            }
            0x78 => {
                // VK_F9 toggles manual capture override
                toggle_user_mouse_capture(hwnd);
                Some(0)
            }
            0xDB if native_mouse_enabled() => {
                // '[' decreases sensitivity
                adjust_mouse_sensitivity(1.0 / 1.15);
                Some(0)
            }
            0xDD if native_mouse_enabled() => {
                // ']' increases sensitivity
                adjust_mouse_sensitivity(1.15);
                Some(0)
            }
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(virtual_key: u8) -> KeyState {
        KeyState {
            scan_code: letter_position(virtual_key).unwrap_or(u32::from(virtual_key) + 0x100),
            virtual_key,
            ..Default::default()
        }
    }

    #[test]
    fn mouse_delta_shares_across_blending_cameras_in_same_tick() {
        CAPTURED.store(false, Ordering::SeqCst);
        RAW_DX.store(12, Ordering::SeqCst);
        RAW_DY.store(-7, Ordering::SeqCst);
        assert_eq!(take_mouse_delta_at(0x1000, 10_000), (0, 0));

        CAPTURED.store(true, Ordering::SeqCst);
        RAW_DX.store(24, Ordering::SeqCst);
        RAW_DY.store(-9, Ordering::SeqCst);
        assert_eq!(take_mouse_delta_at(0x1000, 20_000), (24, -9));
        // Second camera blending in the same tick gets the same delta.
        assert_eq!(take_mouse_delta_at(0x2000, 20_500), (24, -9));
        // Next frame for camera 1 consumes fresh delta (now 0).
        assert_eq!(take_mouse_delta_at(0x1000, 36_000), (0, 0));
        CAPTURED.store(false, Ordering::SeqCst);
    }

    #[test]
    fn menu_and_pause_states_release_and_recapture_mouse() {
        assert!(should_capture_mouse(true, true, true, false));
        assert!(!should_capture_mouse(true, true, true, true));
        assert!(!should_capture_mouse(true, true, false, false));
        assert!(!should_capture_mouse(true, false, true, false));
        assert!(!should_capture_mouse(false, true, true, false));
    }

    #[test]
    fn radial_wheel_cursor_selects_sectors_clamps_and_holds_steady() {
        let mut ws = WheelState::default();
        let ctx = |now_us| WheelStepCtx {
            now_us,
            ..Default::default()
        };
        // Opening frame initializes wheel state and ignores pre-open mouse deltas.
        assert_eq!(
            step_radial_wheel(&mut ws, true, 120, -80, 0.008, ctx(1_000)),
            RadialWheelOut::default()
        );
        assert!(ws.active && ws.cursor_initialized);

        // Small tremor inside deadzone stays neutral.
        assert_eq!(
            step_radial_wheel(&mut ws, true, 10, 0, 0.008, ctx(17_000)),
            RadialWheelOut::default()
        );

        // Moving right deflects to >= 0.90 on right_x.
        let out = step_radial_wheel(&mut ws, true, 80, 0, 0.008, ctx(33_000));
        assert!(
            out.right_x >= 0.90
                && out.right_y.abs() < 1e-5
                && out.lt_override.is_none()
                && out.rt_override.is_none(),
            "got {out:?}"
        );

        // Holding mouse still preserves the selected sector.
        let held = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(49_000));
        assert_eq!(held, out);

        // Overshooting far right clamps to unit disk so moving up-left switches without wind-up lag.
        let _ = step_radial_wheel(&mut ws, true, 500, 0, 0.008, ctx(65_000));
        assert!((ws.cx - 1.0).abs() < 1e-5);
        let up_left = step_radial_wheel(&mut ws, true, -160, -160, 0.008, ctx(81_000));
        assert!(
            up_left.right_x < 0.0 && up_left.right_y > 0.7,
            "expected upper-left switch, got {up_left:?}"
        );

        // Closing resets state completely.
        assert_eq!(
            step_radial_wheel(&mut ws, false, 50, 50, 0.008, ctx(97_000)),
            RadialWheelOut::default()
        );
        assert!(!ws.active && !ws.cursor_initialized && ws.cx == 0.0 && ws.cy == 0.0);
    }

    #[test]
    fn radial_wheel_scroll_down_pulses_rt_and_up_pulses_lt_with_invert() {
        let mut ws = WheelState::default();
        let ctx = |now_us| WheelStepCtx {
            now_us,
            ..Default::default()
        };
        let _ = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(10_000));

        // Scroll down (delta < 0) -> RT (1.0), then Gap (0.0), then Idle (None).
        queue_wheel_scroll(&mut ws, -120, false);
        let p1 = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(20_000));
        assert_eq!((p1.lt_override, p1.rt_override), (None, Some(1.0)));
        assert_eq!(
            step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(50_000)).rt_override,
            Some(1.0)
        );
        // After >= 45ms -> Gap(0.0)
        assert_eq!(
            step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(70_000)).rt_override,
            Some(0.0)
        );
        // After >= 45ms gap -> Idle(None)
        let idle = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(120_000));
        assert_eq!((idle.lt_override, idle.rt_override), (None, None));

        // Scroll up (delta > 0) -> LT (1.0), invertible with invert=true -> RT (1.0).
        queue_wheel_scroll(&mut ws, 120, false);
        let up = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(130_000));
        assert_eq!((up.lt_override, up.rt_override), (Some(1.0), None));
        assert_eq!(
            step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(180_000)).lt_override,
            Some(0.0)
        );
        assert_eq!(
            step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(230_000)).lt_override,
            None
        );

        queue_wheel_scroll(&mut ws, -120, true);
        let inv = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx(240_000));
        assert_eq!((inv.lt_override, inv.rt_override), (Some(1.0), None));
    }

    #[test]
    fn radial_wheel_scroll_inserts_pre_release_when_trigger_held_by_throttle() {
        let mut ws = WheelState::default();
        let ctx_held = |now_us, engine_time_ms, pad_delivered_ts| WheelStepCtx {
            now_us,
            engine_time_ms: Some(engine_time_ms),
            pad_delivered_ts,
            base_lt: 0.0,
            base_rt: 1.0, // e.g. W held while driving
        };
        // Idle while W is held: no trigger override, throttle stays untouched.
        let idle = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(10_000, 100, 10_000));
        assert_eq!((idle.lt_override, idle.rt_override), (None, None));

        // Scroll down 2 notches while W is still held: PreRelease(0.0) -> Pulse(1.0) -> Gap(0.0) -> Pulse(1.0) -> Gap(0.0) -> Idle(None).
        queue_wheel_scroll(&mut ws, -240, false);
        let pre = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(20_000, 100, 10_000));
        assert_eq!(pre.rt_override, Some(0.0));
        // Still holding PreRelease until game both reads it and steps sim frame.
        let pre_wait = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(28_000, 100, 20_000));
        assert_eq!(pre_wait.rt_override, Some(0.0));

        // Game read PreRelease (ts=20_000) and sim frame advanced (100 -> 116): Pulse(1.0) begins.
        let pulse1 = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(36_000, 116, 20_000));
        assert_eq!(pulse1.rt_override, Some(1.0));
        // Before 45ms, even with sim advance + delivery, Pulse holds 1.0.
        let pulse1_early = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(60_000, 133, 36_000));
        assert_eq!(pulse1_early.rt_override, Some(1.0));
        // At 15 FPS (>= 45ms elapsed, e.g. 85ms, but sim frame still 116 or not delivered yet): Pulse STILL holds!
        let pulse1_slow = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(85_000, 116, 36_000));
        assert_eq!(pulse1_slow.rt_override, Some(1.0));
        // Once >= 45ms AND sim frame advanced AND delivered: Gap(0.0).
        let gap1 = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(90_000, 166, 36_000));
        assert_eq!(gap1.rt_override, Some(0.0));

        // Second notch skips PreRelease because Gap already held RT at 0.0.
        let pulse2 = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(140_000, 216, 90_000));
        assert_eq!(pulse2.rt_override, Some(1.0));
        let gap2 = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(190_000, 266, 140_000));
        assert_eq!(gap2.rt_override, Some(0.0));
        let done = step_radial_wheel(&mut ws, true, 0, 0, 0.008, ctx_held(240_000, 316, 190_000));
        assert_eq!(done.rt_override, None);
    }

    #[test]
    fn radial_wheel_scroll_before_first_poll_does_not_pollute_cursor() {
        // Simulates `on_mouse_wheel` firing before first `step_radial_wheel` poll.
        let mut ws = WheelState {
            active: true,
            ..Default::default()
        };
        queue_wheel_scroll(&mut ws, -120, false);

        // Pre-open camera deltas (500, -300) must be discarded while queued scroll still pulses RT.
        let first = step_radial_wheel(
            &mut ws,
            true,
            500,
            -300,
            0.008,
            WheelStepCtx {
                now_us: 10_000,
                ..Default::default()
            },
        );
        assert_eq!(first.right_x, 0.0);
        assert_eq!(first.right_y, 0.0);
        assert_eq!(first.rt_override, Some(1.0));
        assert_eq!((ws.cx, ws.cy), (0.0, 0.0));
        assert!(ws.cursor_initialized);
    }

    #[test]
    fn driver_vs_passenger_seat_remaps_throttle_pitch_and_mouse_buttons() {
        let keys = vec![key(b'W'), key(b'F'), key(0x20), key(0xA0), key(0xA2)];
        // On foot / passenger: W drives left_y, LShift/LCtrl press L3/R3.
        let on_foot = fallback_for_seat(&keys, VehicleSeat::None);
        assert_eq!(on_foot.left_y, 1.0);
        assert_eq!(on_foot.right_trigger, 0.0);
        assert_eq!(on_foot.buttons, A | LEFT_STICK | RIGHT_STICK);

        let passenger = fallback_for_seat(&keys, VehicleSeat::Passenger);
        assert_eq!(passenger, on_foot);

        // Driver: W/S -> RT/LT, disconnected from left_y; LShift/LCtrl -> left_y (+1/-1) with L3/R3 suppressed; F -> L3 horn kept.
        let driver = fallback_for_seat(&[key(b'W'), key(b'F'), key(0x20)], VehicleSeat::Driver);
        assert_eq!(driver.right_trigger, 1.0);
        assert_eq!(driver.left_trigger, 0.0);
        assert_eq!(driver.left_y, 0.0);
        assert_eq!(driver.buttons, A | LEFT_STICK);

        let driver_brake = fallback_for_seat(&[key(b'S'), key(0xA2)], VehicleSeat::Driver);
        assert_eq!(driver_brake.left_trigger, 1.0);
        assert_eq!(driver_brake.left_y, -1.0);
        assert_eq!(driver_brake.buttons, 0); // LCtrl -> R3 suppressed

        let driver_pitch = fallback_for_seat(&[key(0xA0), key(0xA1), key(0xA3)], VehicleSeat::Driver);
        assert_eq!(driver_pitch.left_y, 1.0);
        assert_eq!(driver_pitch.buttons, 0); // LShift/RShift -> L3 & RCtrl -> R3 suppressed

        // Driver mouse buttons when wheel closed: RMB -> LB, LMB -> RB, MMB -> R3.
        assert_eq!(
            overlay_mouse_mapping(VehicleSeat::Driver, false, true, true, true),
            (LEFT_SHOULDER | RIGHT_SHOULDER | RIGHT_STICK, 0.0, 0.0)
        );
        // Driver mouse buttons when wheel open: LB/RB and LT/RT stay unmapped.
        assert_eq!(
            overlay_mouse_mapping(VehicleSeat::Driver, true, true, true, false),
            (0, 0.0, 0.0)
        );
        // Passenger / None / AircraftPilot keep RMB -> LT, LMB -> RT.
        assert_eq!(
            overlay_mouse_mapping(VehicleSeat::Passenger, false, true, true, false),
            (0, 1.0, 1.0)
        );
        assert_eq!(
            overlay_mouse_mapping(VehicleSeat::None, false, true, false, true),
            (RIGHT_STICK, 0.0, 1.0)
        );
        assert_eq!(
            overlay_mouse_mapping(VehicleSeat::AircraftPilot, false, true, true, true),
            (RIGHT_STICK, 1.0, 1.0)
        );

        // AircraftPilot keeps stock VIctory flight mapping: W/S -> left_y pitch, Z/C -> LT/RT, Shift/Ctrl -> L3/R3.
        let pilot = fallback_for_seat(&keys, VehicleSeat::AircraftPilot);
        assert_eq!(pilot, on_foot);
        let pilot_pitch_down = fallback_for_seat(
            &[key(b'S'), key(b'Z'), key(b'C')],
            VehicleSeat::AircraftPilot,
        );
        assert_eq!(pilot_pitch_down.left_y, -1.0);
        assert_eq!(pilot_pitch_down.left_trigger, 1.0);
        assert_eq!(pilot_pitch_down.right_trigger, 1.0);
    }

    #[test]
    fn effective_base_triggers_matches_one_pad_and_multi_pad_poll_rules() {
        let keys = vec![key(b'W')];
        let pad0 = PadState::default();
        let pads_with_real = [Some(pad0), None, None, None];
        let no_pads = [None, None, None, None];

        // one_pad=true merges keyboard driver W -> rt=1.0 even with a real pad idle.
        assert_eq!(
            effective_base_triggers(true, &pads_with_real, &keys, VehicleSeat::Driver, 0.0, 0.0),
            (0.0, 1.0)
        );
        // one_pad=false with a real pad uses the real pad (0.0), avoiding false PreRelease stalls.
        assert_eq!(
            effective_base_triggers(false, &pads_with_real, &keys, VehicleSeat::Driver, 0.0, 0.0),
            (0.0, 0.0)
        );
        // one_pad=false with no real pad uses fallback_for_seat (W -> rt=1.0).
        assert_eq!(
            effective_base_triggers(false, &no_pads, &keys, VehicleSeat::Driver, 0.0, 0.0),
            (0.0, 1.0)
        );
    }

    #[test]
    fn input_mode_priority_respects_f1_map_menu_wheel_gameplay() {
        assert_eq!(resolve_input_mode(true, true, true, true, true), InputMode::F1Menu);
        assert_eq!(resolve_input_mode(false, true, true, true, true), InputMode::Map);
        assert_eq!(resolve_input_mode(false, false, true, true, true), InputMode::Menu);
        assert_eq!(resolve_input_mode(false, false, false, true, true), InputMode::RadialWheel);
        assert_eq!(resolve_input_mode(false, false, false, false, true), InputMode::Gameplay);
        assert_eq!(resolve_input_mode(false, false, false, true, false), InputMode::Idle);

        assert_eq!(resolve_ui_mode(true, true, true, true), UiMode::None);
        assert_eq!(resolve_ui_mode(false, false, true, true), UiMode::None);
        assert_eq!(resolve_ui_mode(false, true, true, true), UiMode::Map);
        assert_eq!(resolve_ui_mode(false, true, false, true), UiMode::Menu);
        assert_eq!(resolve_ui_mode(false, true, false, false), UiMode::None);
    }

    #[test]
    fn map_drag_threshold_distinguishes_click_vs_drag_and_mmb() {
        let mut ui = UiState::default();
        let ctx = |now_us| WheelStepCtx {
            now_us,
            ..Default::default()
        };
        let phys = |lmb, rmb, mmb, xb1, xb2| PhysMouseButtons {
            lmb,
            rmb,
            mmb,
            xb1,
            xb2,
        };
        let idle_phys = PhysMouseButtons::default();
        ui.sync_mode(UiMode::Map, false, false, false);

        // Short LMB click (<= 3 px motion < 4 px threshold) -> no drag, A pulse on release.
        ui.on_lmb_down(UiMode::Map, 100, 100, ctx(1_000));
        let (dx, dy, started) = ui.on_mouse_move(UiMode::Map, 102, 102);
        assert_eq!((dx, dy, started), (0, 0, false));
        assert!(!ui.is_map_dragging());
        let (during_press, _) = ui.step(UiMode::Map, ctx(5_000), phys(true, false, false, false, false));
        assert_eq!(during_press.buttons, 0);

        let ended = ui.on_lmb_up(UiMode::Map, ctx(10_000));
        assert!(!ended);
        let (after_click, _) = ui.step(UiMode::Map, ctx(20_000), idle_phys);
        assert_eq!(after_click.buttons, A);
        let (expired, _) = ui.step(
            UiMode::Map,
            WheelStepCtx {
                now_us: 25_000,
                pad_delivered_ts: 20_000,
                ..Default::default()
            },
            idle_phys,
        );
        assert_eq!(expired.buttons, 0);

        // LMB drag (>= 4 px threshold) -> starts drag, emits deltas, NO A pulse on release.
        ui.on_lmb_down(UiMode::Map, 200, 200, ctx(80_000));
        let (dx1, dy1, started1) = ui.on_mouse_move(UiMode::Map, 204, 200);
        assert_eq!((dx1, dy1, started1), (4, 0, true));
        assert!(ui.is_map_dragging());
        let (dx2, dy2, started2) = ui.on_mouse_move(UiMode::Map, 210, 205);
        assert_eq!((dx2, dy2, started2), (6, 5, false));
        let ended = ui.on_lmb_up(UiMode::Map, ctx(90_000));
        assert!(ended);
        assert!(!ui.is_map_dragging());
        let (after_drag, _) = ui.step(UiMode::Map, ctx(95_000), idle_phys);
        assert_eq!(after_drag.buttons, 0);

        // MMB short click -> X pulse; MMB drag -> drag deltas without X pulse.
        ui.on_mmb_down(UiMode::Map, 300, 300);
        let _ = ui.on_mouse_move(UiMode::Map, 301, 301);
        assert!(!ui.on_mmb_up(UiMode::Map, ctx(100_000)));
        let (mmb_click, _) = ui.step(UiMode::Map, ctx(110_000), idle_phys);
        assert_eq!(mmb_click.buttons, X);
        let _ = ui.step(
            UiMode::Map,
            WheelStepCtx {
                now_us: 120_000,
                pad_delivered_ts: 110_000,
                ..Default::default()
            },
            idle_phys,
        );

        ui.on_mmb_down(UiMode::Map, 300, 300);
        let (mdx, mdy, mstart) = ui.on_mouse_move(UiMode::Map, 300, 305);
        assert_eq!((mdx, mdy, mstart), (0, 5, true));
        assert!(ui.on_mmb_up(UiMode::Map, ctx(170_000)));
        let (mmb_drag_done, _) = ui.step(UiMode::Map, ctx(175_000), idle_phys);
        assert_eq!(mmb_drag_done.buttons, 0);
    }

    #[test]
    fn menu_mouse_entry_swallow_clicks_tabs_and_wheel_handshake() {
        let mut ui = UiState::default();
        let ctx = |now_us, engine_ms, delivered| WheelStepCtx {
            now_us,
            engine_time_ms: Some(engine_ms),
            pad_delivered_ts: delivered,
            ..Default::default()
        };
        let phys = |lmb, rmb, mmb, xb1, xb2| PhysMouseButtons {
            lmb,
            rmb,
            mmb,
            xb1,
            xb2,
        };
        let idle_phys = PhysMouseButtons::default();

        // Entering Menu while LMB/RMB are already physically held swallows both until released.
        ui.sync_mode(UiMode::Menu, true, true, false);
        ui.on_lmb_down(UiMode::Menu, 10, 10, ctx(1_000, 10, 0));
        ui.on_rmb_down(UiMode::Menu, ctx(1_000, 10, 0));
        let (held_entry, _) = ui.step(UiMode::Menu, ctx(2_000, 10, 0), phys(true, true, false, false, false));
        assert_eq!(held_entry.buttons, 0);

        // Releasing clears entry swallow; fresh clicks trigger A / B / LB / RB.
        let _ = ui.on_lmb_up(UiMode::Menu, ctx(5_000, 10, 0));
        ui.on_rmb_up();
        ui.on_lmb_down(UiMode::Menu, 10, 10, ctx(10_000, 10, 0));
        let (a_pad, _) = ui.step(UiMode::Menu, ctx(20_000, 10, 0), phys(true, false, false, false, false));
        assert_eq!(a_pad.buttons, A);
        let _ = ui.on_lmb_up(UiMode::Menu, ctx(25_000, 10, 0));
        let (a_settled, _) = ui.step(UiMode::Menu, ctx(80_000, 30, 20_000), idle_phys);
        assert_eq!(a_settled.buttons, 0);

        ui.on_rmb_down(UiMode::Menu, ctx(90_000, 40, 80_000));
        ui.on_xbutton_down(UiMode::Menu, 1, ctx(90_000, 40, 80_000));
        ui.on_xbutton_down(UiMode::Menu, 2, ctx(90_000, 40, 80_000));
        let (btns, _) = ui.step(UiMode::Menu, ctx(100_000, 40, 80_000), phys(false, true, false, true, true));
        assert_eq!(btns.buttons, B | LEFT_SHOULDER | RIGHT_SHOULDER);
        ui.on_rmb_up();
        ui.on_xbutton_up(1);
        ui.on_xbutton_up(2);
        let _ = ui.step(UiMode::Menu, ctx(160_000, 60, 100_000), idle_phys);

        // Wheel scroll in Menu: 2 notches down with frozen pause engine_ms -> fast frame-consumed
        // stepping (Pulse -> >=12ms + delivered -> Gap -> Pulse -> Gap -> Idle).
        ui.queue_wheel(UiMode::Menu, -240, false);
        let (p1, _) = ui.step(UiMode::Menu, ctx(200_000, 100, 160_000), idle_phys);
        assert_eq!(p1.buttons, DOWN);
        // Too early (< 12 ms) -> stays held even if delivered.
        let (p1_early, _) = ui.step(UiMode::Menu, ctx(208_000, 100, 200_000), idle_phys);
        assert_eq!(p1_early.buttons, DOWN);
        // >= 12 ms elapsed, NOT yet delivered, < 80 ms fallback -> stays held.
        let (p1_undelivered, _) = ui.step(UiMode::Menu, ctx(220_000, 100, 160_000), idle_phys);
        assert_eq!(p1_undelivered.buttons, DOWN);
        // >= 12 ms AND delivered, even with frozen engine_ms -> advances to Gap(0).
        let (gap1, _) = ui.step(UiMode::Menu, ctx(222_000, 100, 200_000), idle_phys);
        assert_eq!(gap1.buttons, 0);
        // Gap also advances on >= 12 ms + delivered -> second DOWN pulse.
        let (p2, _) = ui.step(UiMode::Menu, ctx(238_000, 100, 222_000), idle_phys);
        assert_eq!(p2.buttons, DOWN);
        // Fallback timeout (>= 80 ms) still advances even without a fresh pad delivery timestamp.
        let (gap2, _) = ui.step(UiMode::Menu, ctx(320_000, 100, 222_000), idle_phys);
        assert_eq!(gap2.buttons, 0);
        let (idle, _) = ui.step(UiMode::Menu, ctx(340_000, 100, 320_000), idle_phys);
        assert_eq!(idle.buttons, 0);

        // Inverted scroll up in Map -> fallback LT (zoom out) when wheel hits trigger path.
        ui.sync_mode(UiMode::Map, false, false, false);
        ui.queue_wheel(UiMode::Map, 120, true);
        let (zoom_out, _) = ui.step(UiMode::Map, ctx(350_000, 100, 340_000), idle_phys);
        assert_eq!((zoom_out.left_trigger, zoom_out.right_trigger), (1.0, 0.0));
    }

    #[test]
    fn ui_cursor_hover_seq_and_map_drag_step_tracking() {
        let mut ui = UiState::default();
        let ctx = WheelStepCtx {
            now_us: 10_000,
            engine_time_ms: Some(100),
            pad_delivered_ts: 0,
            ..Default::default()
        };
        ui.sync_mode(UiMode::Map, false, false, false);
        ui.on_lmb_down(UiMode::Map, 500, 400, ctx);

        // Below 4px threshold: no drag delta emitted, drag not started.
        let (dx0, dy0, started0, _) =
            ui.on_mouse_move_with_norm(UiMode::Map, 502, 401, [0.502, 0.501]);
        assert_eq!((dx0, dy0, started0), (0, 0, false));

        // Crossing 4px threshold emits full accumulated delta and anchor prev_norm from LMB down.
        let (dx1, dy1, started1, prev1) =
            ui.on_mouse_move_with_norm(UiMode::Map, 510, 408, [0.51, 0.51]);
        assert_eq!((dx1, dy1, started1), (10, 8, true));
        assert!((prev1[0] - 0.5).abs() < 1e-6 && (prev1[1] - 0.5).abs() < 1e-6);

        // Next drag segment anchors `prev_norm` at previous step's `lmb_last_norm`.
        let (dx2, dy2, started2, prev2) =
            ui.on_mouse_move_with_norm(UiMode::Map, 520, 412, [0.52, 0.515]);
        assert_eq!((dx2, dy2, started2), (10, 4, false));
        assert!((prev2[0] - 0.51).abs() < 1e-6 && (prev2[1] - 0.51).abs() < 1e-6);

        // Unclamped raw_ui_norm preserves drag deltas near/past window edge; flag toggles cleanly.
        let raw_oob = raw_ui_norm(-100, 900, Some((1000, 800)));
        assert!((raw_oob[0] - (-0.1)).abs() < 1e-6 && (raw_oob[1] - 1.125).abs() < 1e-6);
        set_map_mouse_cursor_active(true);
        assert!(map_mouse_cursor_active());
        set_map_mouse_cursor_active(false);
        assert!(!map_mouse_cursor_active());

        // Hover cursor sequence only triggers once per actual client XY move.
        let first = update_ui_cursor(200, 150, Some((1000, 600)), true);
        assert!((first[0] - 0.2).abs() < 1e-6 && (first[1] - 0.25).abs() < 1e-6);
        let hovered = take_menu_hover_cursor_seq_if_moved().expect("moved cursor");
        assert!((hovered[0] - 0.2).abs() < 1e-6 && (hovered[1] - 0.25).abs() < 1e-6);
        // Same coordinates again -> no duplicate hover emit.
        let _ = update_ui_cursor(200, 150, Some((1000, 600)), true);
        assert_eq!(take_menu_hover_cursor_seq_if_moved(), None);
        // Moving again -> emits new coordinates.
        let _ = update_ui_cursor(250, 300, Some((1000, 600)), true);
        let hovered2 = take_menu_hover_cursor_seq_if_moved().expect("moved cursor again");
        assert!((hovered2[0] - 0.25).abs() < 1e-6 && (hovered2[1] - 0.5).abs() < 1e-6);

        // Map zoom wheel accumulator swaps cleanly to zero.
        MAP_ZOOM_WHEEL_DELTA.store(240, Ordering::Relaxed);
        assert_eq!(take_map_zoom_wheel_delta(), 240);
        assert_eq!(take_map_zoom_wheel_delta(), 0);

        // MapDragStep take clears both step and integer pixel accumulators.
        *lock(&MAP_DRAG_STEP) = Some(MapDragStep {
            prev_norm: [0.5, 0.5],
            cur_norm: [0.55, 0.52],
            dx_px: 50,
            dy_px: 20,
        });
        let step = take_map_drag_step().expect("drag step");
        assert_eq!((step.dx_px, step.dy_px), (50, 20));
        assert!(take_map_drag_step().is_none());
    }

    #[test]
    fn recapture_swallows_held_lmb_rmb_and_mmb_and_fallback_scales() {
        assert_eq!(swallow_on_capture(false, false, false, false), (false, false, false));
        assert_eq!(swallow_on_capture(true, false, false, false), (true, false, false));
        assert_eq!(swallow_on_capture(false, true, true, true), (true, true, true));

        let (lx, ly) = map_drag_stick_fallback(10, -20, 2.5, false);
        assert!(lx < 0.0 && ly < 0.0);
        let (lx_inv, ly_inv) = map_drag_stick_fallback(10, -20, 2.5, true);
        assert!((lx_inv + lx).abs() < 1e-6 && (ly_inv + ly).abs() < 1e-6);
    }
}

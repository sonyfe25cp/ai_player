//! All desktop input goes through a short-lived binding to the captured game.
//! There is no input queue, focus switching or text entry. The watchdog releases
//! both movement and optional steering keys independently of the UI.
use super::capture::Choice;
use anyhow::{Context, Result, ensure};
use std::{
    path::Path,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, POINT, RECT},
        Graphics::{
            Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
            Gdi::{MONITOR_DEFAULTTONULL, MonitorFromPoint, ScreenToClient},
        },
        System::Threading::{
            OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
            QueryFullProcessImageNameW,
        },
        UI::{
            Input::KeyboardAndMouse::*,
            WindowsAndMessaging::{
                GUITHREADINFO, GetClientRect, GetClipCursor, GetCursorPos, GetForegroundWindow,
                GetGUIThreadInfo, GetSystemMetrics, IsIconic, MSG, PM_REMOVE, PeekMessageW,
                SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
                WM_HOTKEY, WindowFromPoint,
            },
        },
    },
    core::{Owned, PWSTR},
};
use windows_capture::window::Window;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum PlayerInput {
    Keyboard(&'static str),
    Mouse,
    ViewChanged,
}

impl std::fmt::Display for PlayerInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Keyboard(reason) => reason,
            Self::Mouse => "玩家正在使用鼠标",
            Self::ViewChanged => "场景目标已变化",
        })
    }
}

impl std::error::Error for PlayerInput {}

pub(super) enum Action<'a> {
    Key(&'a str),
    /// Full-resolution WGC pixels, including any title bar, not the scaled preview.
    Move {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// Click at the end of a movement. Never reposition the cursor for a click.
    Click {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
    /// Interact with a verified scene NPC at the current cursor position.
    RightClick {
        x: u32,
        y: u32,
        width: u32,
        height: u32,
    },
}

pub(super) struct GameWindow {
    window: Window,
    title: String,
    pid: u32,
    // Keep the process object alive so its ID cannot be recycled during a session.
    _process: Owned<HANDLE>,
    stopped: Arc<AtomicBool>,
    held: Arc<Mutex<HeldKeys>>,
    worker: Option<thread::JoinHandle<()>>,
}

struct HeldKey {
    key: VIRTUAL_KEY,
    until: Instant,
}

#[derive(Default)]
struct HeldKeys {
    movement: Option<HeldKey>,
    turn: Option<HeldKey>,
    // A brief takeover must still cancel the plan when the UI wakes up.
    interrupted: Option<PlayerInput>,
    // Only start_forward grants renewal. A timed W must still end on schedule.
    forward_limit: Option<Instant>,
}

enum Hold {
    Timed(VIRTUAL_KEY, Duration),
    Forward(Instant),
}

fn game_identity(title: &str, path: &Path) -> bool {
    matches!(title, "魔兽世界" | "World of Warcraft")
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name.eq_ignore_ascii_case("Wow.exe") || name.eq_ignore_ascii_case("WowClassic.exe")
            })
}

impl GameWindow {
    pub(super) fn bind(choice: &Choice) -> Result<Self> {
        let window = Window::from_raw_hwnd(choice.id as _);
        ensure!(
            window.is_valid()
                && !unsafe { IsIconic(HWND(choice.id as _)) }.as_bool()
                && window.title()? == choice.title,
            "请重新选择可见的魔兽世界窗口"
        );
        let pid = window.process_id()?;
        // Query the executable name only. No process memory access is required.
        let process =
            unsafe { Owned::new(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)?) };
        let mut path = vec![0u16; 32768];
        let mut len = path.len() as u32;
        unsafe {
            QueryFullProcessImageNameW(
                *process,
                PROCESS_NAME_WIN32,
                PWSTR(path.as_mut_ptr()),
                &mut len,
            )?;
        }
        let path = String::from_utf16(&path[..len as usize])?;
        ensure!(
            game_identity(&choice.title, Path::new(&path)) && window.process_id()? == pid,
            "仅允许操作已选中的魔兽世界游戏窗口"
        );

        // A registered hotkey latches even a brief press while the UI is busy.
        // Windows reserves F12 for debuggers, so poll it only as a second stop.
        let stopped = Arc::new(AtomicBool::new(false));
        let signal = stopped.clone();
        let held = Arc::new(Mutex::new(HeldKeys::default()));
        let active_key = held.clone();
        let id = choice.id;
        let (ready, registered) = mpsc::sync_channel(1);
        let worker = thread::Builder::new().spawn(move || unsafe {
            let result = RegisterHotKey(
                None,
                1,
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                VK_F9.0.into(),
            );
            let active = result.is_ok();
            if ready.send(result).is_ok() && active {
                let hwnd = HWND(id as _);
                let mut msg = MSG::default();
                loop {
                    if pressed(VK_F12)
                        || PeekMessageW(&mut msg, None, WM_HOTKEY, WM_HOTKEY, PM_REMOVE).as_bool()
                    {
                        signal.store(true, Ordering::Release);
                    }
                    // Release on time even if rendering or OCR stops making progress.
                    let mut slot = active_key.lock().unwrap_or_else(|e| e.into_inner());
                    if slot.holding() && (!focused(hwnd) || IsIconic(hwnd).as_bool()) {
                        if GetForegroundWindow() == hwnd
                            && !IsIconic(hwnd).as_bool()
                            && mouse_button_down(pressed)
                        {
                            slot.interrupted = Some(PlayerInput::Mouse);
                        } else {
                            signal.store(true, Ordering::Release);
                        }
                    }
                    let stopping = signal.load(Ordering::Acquire);
                    if !slot.watch(Instant::now(), stopping, pressed, send_batch) {
                        signal.store(true, Ordering::Release);
                        // A failed key-up is still owned. Retry even if the UI is hung.
                        slot.release(Instant::now(), true, send_batch);
                    }
                    if stopping {
                        break;
                    }
                    let delay = slot.delay(Instant::now());
                    drop(slot);
                    thread::sleep(delay.min(Duration::from_millis(8)));
                }
            }
            if active {
                let _ = UnregisterHotKey(None, 1);
            }
        })?;
        registered
            .recv()?
            .context("急停快捷键 Ctrl+Alt+F9 注册失败，请检查快捷键冲突")?;
        Ok(Self {
            window,
            title: choice.title.clone(),
            pid,
            _process: process,
            stopped,
            held,
            worker: Some(worker),
        })
    }

    pub(super) fn stop_requested(&self) -> bool {
        if pressed(VK_F12) || (pressed(VK_CONTROL) && pressed(VK_MENU) && pressed(VK_F9)) {
            self.stopped.store(true, Ordering::Release);
        }
        self.stopped.load(Ordering::Acquire)
            || self
                .worker
                .as_ref()
                .is_none_or(thread::JoinHandle::is_finished)
    }

    pub(super) fn is_foreground(&self) -> bool {
        let hwnd = HWND(self.window.as_raw_hwnd());
        self.window.is_valid()
            && self.window.process_id().ok() == Some(self.pid)
            && self.window.title().is_ok_and(|title| title == self.title)
            && unsafe { !IsIconic(hwnd).as_bool() && GetForegroundWindow() == hwnd }
    }

    fn check_input(&self) -> Result<()> {
        let hwnd = HWND(self.window.as_raw_hwnd());
        ensure!(!self.stop_requested(), "已急停游戏操作");
        ensure!(self.is_foreground(), "游戏窗口失去焦点");
        self.check_interruption()?;
        if let Some(input) = conflicting_input(pressed) {
            return Err(input.into());
        }
        ensure!(focused(hwnd), "有其他控件正在接收输入");
        Ok(())
    }

    pub(super) fn mouse_in_use(&self) -> bool {
        mouse_button_down(pressed)
    }

    pub(super) fn check_interruption(&self) -> Result<()> {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .check_interruption()
    }

    pub(super) fn holding(&self) -> bool {
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .holding()
    }

    fn movement_guard(&self) -> Result<MutexGuard<'_, HeldKeys>> {
        // Check process/title outside the watchdog's lock. Recheck focus and
        // cancellation inside it, immediately before publishing a press.
        self.check_input()?;
        let slot = self.held.lock().unwrap_or_else(|e| e.into_inner());
        slot.check_interruption()?;
        ensure!(
            !slot.other_movement(pressed),
            PlayerInput::Keyboard("玩家正在使用移动按键")
        );
        ensure!(!self.mouse_in_use(), PlayerInput::Mouse);
        ensure!(
            !self.stop_requested() && focused(HWND(self.window.as_raw_hwnd())),
            "已急停或游戏失去焦点"
        );
        Ok(slot)
    }

    pub(super) fn hold(&mut self, key: &str, duration: Duration) -> Result<()> {
        let key = movement_key(key, duration)?;
        self.movement_guard()?
            .start(Instant::now(), Hold::Timed(key, duration), send_batch)
    }

    pub(super) fn start_forward(&mut self, until: Instant) -> Result<()> {
        self.movement_guard()?
            .start(Instant::now(), Hold::Forward(until), send_batch)
    }

    pub(super) fn renew_forward(
        &mut self,
        until: Instant,
        turn: Option<(&str, Duration)>,
    ) -> Result<bool> {
        self.movement_guard()?
            .renew(Instant::now(), until, turn, send_batch)
    }

    pub(super) fn cancel_hold(&mut self) {
        let mut slot = self.held.lock().unwrap_or_else(|e| e.into_inner());
        if !slot.release(Instant::now(), true, send_batch) {
            self.stopped.store(true, Ordering::Release);
        }
    }

    pub(super) fn end_order(&mut self) {
        self.cancel_hold();
        self.held
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .interrupted = None;
    }

    pub(super) fn cursor(&self, width: u32, height: u32) -> Result<(u32, u32)> {
        let hwnd = HWND(self.window.as_raw_hwnd());
        self.check_input()?;
        let bounds = frame_bounds(hwnd, width, height)?;
        let screen = cursor_position(hwnd)?;
        frame_pixel(bounds, screen)
    }

    pub(super) fn send(&self, action: Action<'_>) -> Result<()> {
        ensure!(!self.holding(), "请等待当前移动结束");
        let hwnd = HWND(self.window.as_raw_hwnd());
        self.check_input()?;
        let events: &[INPUT] = match action {
            Action::Key(name) => {
                let key = virtual_key(name).context("不支持此游戏按键")?;
                ensure!(!pressed(key), PlayerInput::Keyboard("玩家正在使用该按键"));
                &key_events(key)
            }
            Action::Move {
                x,
                y,
                width,
                height,
            } => {
                let bounds = frame_bounds(hwnd, width, height)?;
                // Do not pull a pointer that has left the game back into it.
                frame_pixel(bounds, cursor_position(hwnd)?)?;
                let screen = frame_point(bounds, x, y)?;
                check_position(hwnd, screen)?;
                let (dx, dy) = desktop_position(screen)?;
                &move_events(dx, dy)
            }
            Action::Click {
                x,
                y,
                width,
                height,
            }
            | Action::RightClick {
                x,
                y,
                width,
                height,
            } => {
                let bounds = frame_bounds(hwnd, width, height)?;
                check_position(hwnd, frame_point(bounds, x, y)?)?;
                let current = frame_pixel(bounds, cursor_position(hwnd)?)?;
                ensure!(on_target(current, (x, y)), PlayerInput::Mouse);
                &click_events(matches!(action, Action::RightClick { .. }))
            }
        };
        ensure!(
            !self.stop_requested() && unsafe { GetForegroundWindow() == hwnd },
            "已急停或游戏失去焦点"
        );
        ensure!(!self.mouse_in_use(), PlayerInput::Mouse);
        send_events(events, send_batch)
    }
}

impl Drop for GameWindow {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.cancel_hold();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn pressed(key: VIRTUAL_KEY) -> bool {
    unsafe { GetAsyncKeyState(key.0.into()) < 0 }
}

fn focused(hwnd: HWND) -> bool {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetGUIThreadInfo(0, &mut gui).is_ok()
            && receives_input(hwnd, &gui)
            && GetForegroundWindow() == hwnd
    }
}

const MOVEMENT: [VIRTUAL_KEY; 10] = [
    VK_W, VK_A, VK_S, VK_D, VK_Q, VK_E, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT,
];

fn movement_key(name: &str, duration: Duration) -> Result<VIRTUAL_KEY> {
    ensure!(
        (Duration::from_millis(100)..=Duration::from_millis(800)).contains(&duration),
        "移动时长应为 100–800 毫秒"
    );
    virtual_key(name)
        .filter(|key| MOVEMENT.contains(key))
        .context("仅可长按 WASDQE 或方向键")
}

fn check_lease(now: Instant, until: Instant) -> Result<()> {
    ensure!(
        now < until && until <= now + Duration::from_millis(350),
        "连续移动需要 350 毫秒内的有效截止时间"
    );
    Ok(())
}

impl HeldKey {
    fn press(key: VIRTUAL_KEY, until: Instant, send: impl FnOnce(&[INPUT]) -> u32) -> Result<Self> {
        ensure!(send(&key_events(key)[..1]) == 1, "Windows 未发送移动按键");
        Ok(Self { key, until })
    }
}

impl HeldKeys {
    fn watch(
        &mut self,
        now: Instant,
        stopping: bool,
        down: impl Fn(VIRTUAL_KEY) -> bool,
        send: impl FnMut(&[INPUT]) -> u32,
    ) -> bool {
        if self.holding() {
            if self.other_movement(&down) {
                self.interrupted = Some(PlayerInput::Keyboard("玩家已接管移动"));
            } else if let Some(input) = conflicting_input(down) {
                self.interrupted = Some(input);
            }
        }
        self.release(now, stopping || self.interrupted.is_some(), send)
    }

    fn check_interruption(&self) -> Result<()> {
        if let Some(input) = self.interrupted {
            return Err(input.into());
        }
        Ok(())
    }

    fn holding(&self) -> bool {
        self.movement.is_some() || self.turn.is_some()
    }

    fn other_movement(&self, down: impl FnMut(VIRTUAL_KEY) -> bool) -> bool {
        MOVEMENT
            .into_iter()
            .filter(|&key| {
                self.movement.as_ref().is_none_or(|held| held.key != key)
                    && self.turn.as_ref().is_none_or(|held| held.key != key)
            })
            .any(down)
    }

    fn delay(&self, now: Instant) -> Duration {
        self.movement
            .iter()
            .chain(&self.turn)
            .map(|key| key.until.saturating_duration_since(now))
            .min()
            .unwrap_or(Duration::MAX)
    }

    fn start(
        &mut self,
        now: Instant,
        hold: Hold,
        send: impl FnOnce(&[INPUT]) -> u32,
    ) -> Result<()> {
        ensure!(!self.holding(), "已有移动按键按下");
        let (key, until, limit) = match hold {
            Hold::Timed(key, duration) => (key, now + duration, None),
            Hold::Forward(until) => {
                check_lease(now, until)?;
                (VK_W, until, Some(now + Duration::from_secs(6)))
            }
        };
        // Publish only a successful press under the watchdog's lock.
        self.movement = Some(HeldKey::press(key, until, send)?);
        self.forward_limit = limit;
        Ok(())
    }

    fn renew(
        &mut self,
        now: Instant,
        until: Instant,
        turn: Option<(&str, Duration)>,
        send: impl FnOnce(&[INPUT]) -> u32,
    ) -> Result<bool> {
        let (Some(movement), Some(limit)) = (&mut self.movement, self.forward_limit) else {
            return Ok(false);
        };
        // A late UI tick must never revive a hold, even if it beats the
        // watchdog to the lock. W is never re-sent here.
        if now >= movement.until {
            return Ok(false);
        }
        check_lease(now, until)?;
        ensure!(until <= limit, "连续移动超过六秒上限");
        if let Some((key, duration)) = turn {
            ensure!(
                matches!(key, "A" | "D")
                    && (Duration::from_millis(10)..=Duration::from_millis(60)).contains(&duration),
                "前进时只可用 A/D 微调 10–60 毫秒"
            );
            if self.turn.is_none() && now + duration <= until {
                let key = if key == "A" { VK_A } else { VK_D };
                self.turn = Some(HeldKey::press(key, now + duration, send)?);
            }
        }
        movement.until = until;
        Ok(true)
    }

    fn release(
        &mut self,
        now: Instant,
        force: bool,
        mut send: impl FnMut(&[INPUT]) -> u32,
    ) -> bool {
        let stopping = force || self.movement.as_ref().is_none_or(|held| now >= held.until);
        let turn_ok = release_due(&mut self.turn, now, stopping, &mut send);
        // Always try both releases. A failed turn release also stops W.
        if stopping || !turn_ok {
            self.forward_limit = None;
        }
        let movement_ok = release_due(&mut self.movement, now, stopping || !turn_ok, send);
        turn_ok && movement_ok
    }
}

fn release_due(
    slot: &mut Option<HeldKey>,
    now: Instant,
    force: bool,
    send: impl FnOnce(&[INPUT]) -> u32,
) -> bool {
    if let Some(held) = slot
        && (force || now >= held.until)
    {
        if send(&key_events(held.key)[1..]) != 1 {
            // Keep the outstanding release for the cancellation path to retry.
            return false;
        }
        *slot = None;
    }
    true
}

fn receives_input(hwnd: HWND, gui: &GUITHREADINFO) -> bool {
    !hwnd.is_invalid()
        && gui.hwndActive == hwnd
        && gui.hwndFocus == hwnd
        && (gui.hwndCapture.is_invalid() || gui.hwndCapture == hwnd)
        && gui.hwndMenuOwner.is_invalid()
        && gui.hwndMoveSize.is_invalid()
        && gui.hwndCaret.is_invalid()
}

fn conflicting_input(mut down: impl FnMut(VIRTUAL_KEY) -> bool) -> Option<PlayerInput> {
    if [VK_CONTROL, VK_MENU, VK_SHIFT, VK_LWIN, VK_RWIN]
        .into_iter()
        .any(&mut down)
    {
        Some(PlayerInput::Keyboard("玩家正在使用修饰键"))
    } else {
        mouse_button_down(down).then_some(PlayerInput::Mouse)
    }
}

fn mouse_button_down(down: impl FnMut(VIRTUAL_KEY) -> bool) -> bool {
    [VK_LBUTTON, VK_RBUTTON, VK_MBUTTON, VK_XBUTTON1, VK_XBUTTON2]
        .into_iter()
        .any(down)
}

pub(super) fn valid_key(name: &str) -> bool {
    virtual_key(name).is_some()
}

/// Slots are one-based. The tenth slot is the top-row zero key.
pub(super) fn skill_key(allowed: &str, slot: u8) -> Option<&'static str> {
    const KEYS: [&str; 10] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "0"];
    let key = *KEYS.get(usize::from(slot.checked_sub(1)?))?;
    allowed.contains(key).then_some(key)
}

fn virtual_key(name: &str) -> Option<VIRTUAL_KEY> {
    Some(match name.trim().to_ascii_uppercase().as_str() {
        "TAB" => VK_TAB,
        "SPACE" => VK_SPACE,
        "UP" => VK_UP,
        "DOWN" => VK_DOWN,
        "LEFT" => VK_LEFT,
        "RIGHT" => VK_RIGHT,
        key => match key.as_bytes() {
            [c] if c.is_ascii_alphanumeric() => VIRTUAL_KEY(u16::from(*c)),
            [b'F', n @ b'1'..=b'9'] => VIRTUAL_KEY(VK_F1.0 + u16::from(n - b'1')),
            [b'F', b'1', b'0'] => VK_F10,
            [b'F', b'1', b'1'] => VK_F11,
            _ => return None,
        },
    })
}

fn key_events(key: VIRTUAL_KEY) -> [INPUT; 2] {
    let flags = if matches!(key, VK_UP | VK_DOWN | VK_LEFT | VK_RIGHT) {
        KEYEVENTF_EXTENDEDKEY
    } else {
        KEYBD_EVENT_FLAGS::default()
    };
    [flags, flags | KEYEVENTF_KEYUP].map(|flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwFlags: flags,
                ..Default::default()
            },
        },
    })
}

fn mouse_input(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                dwFlags: flags,
                ..Default::default()
            },
        },
    }
}

fn move_events(dx: i32, dy: i32) -> [INPUT; 1] {
    [mouse_input(
        dx,
        dy,
        MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK,
    )]
}

fn click_events(right: bool) -> [INPUT; 2] {
    let flags = if right {
        [MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP]
    } else {
        [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]
    };
    flags.map(|flags| mouse_input(0, 0, flags))
}

fn send_batch(batch: &[INPUT]) -> u32 {
    unsafe { SendInput(batch, size_of::<INPUT>() as i32) }
}

fn send_events(events: &[INPUT], mut send: impl FnMut(&[INPUT]) -> u32) -> Result<()> {
    let count = send(events) as usize;
    if events.len() == 2 && count == 1 {
        // A partial insertion ending on press may leave the key/button down.
        // Only release it; never replay a press or move.
        ensure!(send(&events[count..]) == 1, "释放按键失败，请手动松开按键");
    }
    ensure!(count == events.len(), "Windows 未完整发送游戏操作");
    Ok(())
}

fn contains(rect: RECT, p: POINT) -> bool {
    (rect.left..rect.right).contains(&p.x) && (rect.top..rect.bottom).contains(&p.y)
}

fn check_size(bounds: RECT, width: u32, height: u32) -> Result<()> {
    ensure!(
        width > 0
            && height > 0
            && bounds.right - bounds.left == i32::try_from(width)?
            && bounds.bottom - bounds.top == i32::try_from(height)?,
        "游戏窗口尺寸已变化"
    );
    Ok(())
}

fn frame_point(bounds: RECT, x: u32, y: u32) -> Result<POINT> {
    ensure!(
        x < bounds.left.abs_diff(bounds.right) && y < bounds.top.abs_diff(bounds.bottom),
        "鼠标位置超出画面"
    );
    Ok(POINT {
        x: bounds.left + x as i32,
        y: bounds.top + y as i32,
    })
}

fn frame_pixel(bounds: RECT, screen: POINT) -> Result<(u32, u32)> {
    ensure!(contains(bounds, screen), "鼠标位置超出画面");
    Ok((
        screen.x.abs_diff(bounds.left),
        screen.y.abs_diff(bounds.top),
    ))
}

fn on_target(current: (u32, u32), target: (u32, u32)) -> bool {
    current.0.abs_diff(target.0) <= 1 && current.1.abs_diff(target.1) <= 1
}

fn absolute(pixel: i32, origin: i32, span: i32) -> Result<i32> {
    let offset = i64::from(pixel) - i64::from(origin);
    ensure!(
        (1..=32768).contains(&span) && (0..i64::from(span)).contains(&offset),
        "鼠标位置超出虚拟桌面"
    );
    // Aim at the centre of the pixel's interval in the 16-bit coordinate space.
    Ok(((2 * offset + 1) * 32768 / i64::from(span)) as i32)
}

fn frame_bounds(hwnd: HWND, width: u32, height: u32) -> Result<RECT> {
    let mut bounds = RECT::default();
    unsafe {
        // GetWindowRect also includes invisible resize borders, unlike WGC.
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut bounds).cast(),
            size_of::<RECT>() as u32,
        )?;
    }
    check_size(bounds, width, height)?;
    Ok(bounds)
}

fn cursor_position(hwnd: HWND) -> Result<POINT> {
    let mut screen = POINT::default();
    unsafe { GetCursorPos(&mut screen)? };
    check_position(hwnd, screen).map_err(|_| PlayerInput::Mouse)?;
    Ok(screen)
}

fn check_position(hwnd: HWND, screen: POINT) -> Result<()> {
    let mut client = RECT::default();
    let mut clip = RECT::default();
    unsafe {
        GetClientRect(hwnd, &mut client)?;
        GetClipCursor(&mut clip)?;
        let mut local = screen;
        ensure!(
            ScreenToClient(hwnd, &mut local).as_bool()
                && contains(client, local)
                && contains(clip, screen)
                && !MonitorFromPoint(screen, MONITOR_DEFAULTTONULL).is_invalid()
                && WindowFromPoint(screen) == hwnd,
            "鼠标位置被遮挡或不在游戏客户区内"
        );
    }
    Ok(())
}

fn desktop_position(screen: POINT) -> Result<(i32, i32)> {
    unsafe {
        Ok((
            absolute(
                screen.x,
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
            )?,
            absolute(
                screen.y,
                GetSystemMetrics(SM_YVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            )?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl GameWindow {
        // No HWND, worker or hotkeys. This binding can only be disarmed.
        pub(in crate::desktop) fn inert() -> Self {
            Self {
                window: Window::from_raw_hwnd(std::ptr::null_mut()),
                title: String::new(),
                pid: 0,
                _process: Default::default(),
                stopped: Default::default(),
                held: Default::default(),
                worker: None,
            }
        }
    }

    #[test]
    fn title_alone_cannot_authorize_another_app() {
        let game = Path::new(r"C:\Games\Wow.EXE");
        assert!(game_identity("魔兽世界", game));
        assert!(game_identity("World of Warcraft", game));
        assert!(!game_identity("魔兽世界 - Edge", game));
        assert!(!game_identity("魔兽世界", Path::new("FakeWow.exe")));
        assert!(!game_identity("魔兽世界", Path::new("Wow.exe/other.exe")));
    }

    #[test]
    fn allowed_skill_slots_generate_one_top_row_press_and_release() {
        for (slot, key) in [(2, VK_2), (10, VK_0)] {
            let name = skill_key("20", slot).unwrap();
            let events = key_events(virtual_key(name).unwrap());
            let mut calls = 0;
            send_events(&events, |batch| {
                calls += 1;
                assert_eq!(batch.len(), 2);
                for (index, event) in batch.iter().enumerate() {
                    assert_eq!(event.r#type, INPUT_KEYBOARD);
                    let keyboard = unsafe { event.Anonymous.ki };
                    assert_eq!(keyboard.wVk, key);
                    assert_eq!(keyboard.dwFlags.contains(KEYEVENTF_KEYUP), index == 1);
                }
                2
            })
            .unwrap();
            assert_eq!(calls, 1);
        }
        for slot in [0, 1, 11, 12, 20] {
            assert_eq!(skill_key("20", slot), None);
        }
    }

    #[test]
    fn only_single_game_keys_and_no_stop_key() {
        for (name, key) in [
            ("Tab", VK_TAB),
            ("space", VK_SPACE),
            ("0", VK_0),
            ("9", VK_9),
            ("w", VK_W),
            ("Left", VK_LEFT),
            ("F1", VK_F1),
            ("f9", VK_F9),
            ("F10", VK_F10),
            ("F11", VK_F11),
        ] {
            assert_eq!(virtual_key(name), Some(key));
        }
        for invalid in [
            "", "F0", "F12", "F01", "F13", "Ctrl", "Alt+Tab", "Win", "Enter", "/run", "12", "杀",
        ] {
            assert!(!valid_key(invalid));
        }
        assert_eq!(conflicting_input(|_| false), None);
        for held in [
            VK_CONTROL, VK_SHIFT, VK_MENU, VK_LWIN, VK_RWIN, VK_LBUTTON, VK_RBUTTON,
        ] {
            assert!(conflicting_input(|key| key == held).is_some());
        }
    }

    #[test]
    fn refuse_focus_or_mouse_capture_elsewhere_and_active_text_input() {
        let hwnd = HWND(1 as _);
        let other = HWND(2 as _);
        let gui = GUITHREADINFO {
            hwndActive: hwnd,
            hwndFocus: hwnd,
            ..Default::default()
        };
        assert!(receives_input(hwnd, &gui));
        for blocked in [
            GUITHREADINFO {
                hwndActive: other,
                ..gui
            },
            GUITHREADINFO {
                hwndFocus: other,
                ..gui
            },
            GUITHREADINFO {
                hwndCapture: other,
                ..gui
            },
            GUITHREADINFO {
                hwndMenuOwner: hwnd,
                ..gui
            },
            GUITHREADINFO {
                hwndCaret: hwnd,
                ..gui
            },
        ] {
            assert!(!receives_input(hwnd, &blocked));
        }
    }

    #[test]
    fn require_full_size_and_on_screen_client_pixels() {
        let bounds = RECT {
            left: -1921,
            top: 32,
            right: 1,
            bottom: 1144,
        };
        assert!(check_size(bounds, 1922, 1112).is_ok());
        let screen = frame_point(bounds, 501, 50).unwrap();
        assert_eq!((screen.x, screen.y), (-1420, 82));
        assert_eq!(frame_pixel(bounds, screen).unwrap(), (501, 50));
        assert!(frame_pixel(bounds, POINT { x: 1, y: 82 }).is_err());
        assert!(check_size(bounds, 1280, 741).is_err());
        assert!(frame_point(bounds, 1922, 0).is_err());
        let client = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(!contains(client, POINT { x: 10, y: -1 }));
        assert!(!contains(client, POINT { x: 1920, y: 10 }));
        assert!(contains(client, POINT { x: 0, y: 0 }));
        for x in [-1920, -1420, -1, 0, 1919] {
            let dx = absolute(x, -1920, 3840).unwrap();
            assert_eq!(dx * 3840 / 65536 - 1920, x);
        }
        assert!(absolute(1920, -1920, 3840).is_err());
        assert!(absolute(-1921, -1920, 3840).is_err());
        assert!(absolute(0, 0, 0).is_err());
    }

    #[test]
    fn movement_limits_and_cancellation_release_only_our_held_key() {
        for key in ["W", "a", "s", "D", "Q", "e", "left", "Right", "Up", "down"] {
            for ms in [100, 800] {
                assert!(movement_key(key, Duration::from_millis(ms)).is_ok());
            }
        }
        for (key, ms) in [
            ("W", 99),
            ("A", 801),
            ("F1", 500),
            ("Space", 500),
            ("1", 500),
        ] {
            assert!(movement_key(key, Duration::from_millis(ms)).is_err());
        }
        let now = Instant::now();
        let until = now + Duration::from_millis(200);
        for (time, forced) in [(now, true), (until, false)] {
            let mut slot = Some(HeldKey { key: VK_W, until });
            assert!(release_due(&mut slot, now, false, |_| panic!(
                "early release"
            )));
            assert!(!release_due(&mut slot, time, forced, |_| 0));
            assert!(slot.is_some());
            assert!(release_due(&mut slot, time, forced, |batch| {
                assert_eq!(batch.len(), 1);
                assert_eq!(batch[0].r#type, INPUT_KEYBOARD);
                let event = unsafe { batch[0].Anonymous.ki };
                assert_eq!(event.wVk, VK_W);
                assert!(event.dwFlags.contains(KEYEVENTF_KEYUP));
                1
            }));
            assert!(slot.is_none());
            assert!(release_due(&mut slot, until, true, |_| panic!(
                "unowned key"
            )));
        }
    }

    fn key_event(batch: &[INPUT]) -> (VIRTUAL_KEY, bool) {
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].r#type, INPUT_KEYBOARD);
        let input = unsafe { batch[0].Anonymous.ki };
        (input.wVk, input.dwFlags.contains(KEYEVENTF_KEYUP))
    }

    #[test]
    fn player_takeover_releases_keys_and_stays_latched_until_the_order_is_cancelled() {
        let now = Instant::now();
        let until = now + Duration::from_millis(300);
        for takeover in [VK_SHIFT, VK_RBUTTON, VK_D] {
            let mut window = GameWindow::inert();
            {
                let mut keys = window.held.lock().unwrap();
                keys.start(now, Hold::Forward(until), |_| 1).unwrap();
                keys.renew(now, until, Some(("A", Duration::from_millis(40))), |_| 1)
                    .unwrap();
                let mut events = vec![];
                assert!(keys.watch(
                    now,
                    false,
                    |k| k == takeover,
                    |batch| {
                        events.push(key_event(batch));
                        1
                    }
                ));
                assert_eq!(events, [(VK_A, true), (VK_W, true)]);
                assert!(!keys.holding());
                assert!(keys.watch(now, false, |_| false, |_| panic!("replayed input")));
            }
            let error = window.check_interruption().unwrap_err();
            let input = error.downcast_ref::<PlayerInput>().unwrap();
            if takeover == VK_RBUTTON {
                assert_eq!(*input, PlayerInput::Mouse);
            } else {
                assert!(matches!(input, PlayerInput::Keyboard(_)));
            }
            window.end_order();
            assert!(window.check_interruption().is_ok());
            assert!(!window.stopped.load(Ordering::Acquire));
        }
    }

    #[test]
    fn steering_releases_separately_and_forward_is_pressed_only_once() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut keys = HeldKeys::default();
        let mut events = vec![];
        let mut send = |batch: &[INPUT]| {
            events.push(key_event(batch));
            1
        };
        keys.start(start, Hold::Forward(at(300)), &mut send)
            .unwrap();
        let pulse = Duration::from_millis(40);
        assert!(
            keys.renew(at(100), at(400), Some(("A", pulse)), &mut send)
                .unwrap()
        );
        assert!(!keys.other_movement(|k| k == VK_A || k == VK_W));
        assert!(keys.other_movement(|k| k == VK_D));
        assert_eq!(keys.delay(at(120)), Duration::from_millis(20));
        assert!(
            keys.renew(at(120), at(420), Some(("D", pulse)), &mut send)
                .unwrap()
        );
        assert!(keys.release(at(140), false, &mut send));
        assert!(keys.other_movement(|k| k == VK_A));
        assert!(keys.holding());
        assert!(keys.renew(at(400), at(700), None, &mut send).unwrap());
        assert!(keys.release(at(699), false, &mut send));
        assert!(keys.holding());
        assert!(keys.release(at(700), false, &mut send));
        assert!(!keys.holding());
        assert_eq!(
            events,
            [(VK_W, false), (VK_A, false), (VK_A, true), (VK_W, true)]
        );
    }

    #[test]
    fn renewals_require_a_live_forward_lease_and_obey_both_deadlines() {
        let start = Instant::now();
        let at = |ms| start + Duration::from_millis(ms);
        let mut keys = HeldKeys::default();
        let never = |_: &[INPUT]| panic!("Unexpected key event");
        for until in [start, at(351)] {
            assert!(keys.start(start, Hold::Forward(until), never).is_err());
        }
        assert!(keys.start(start, Hold::Forward(at(300)), |_| 0).is_err());
        assert!(!keys.holding());
        assert!(!keys.renew(start, at(300), None, never).unwrap());
        keys.start(start, Hold::Timed(VK_W, Duration::from_millis(500)), |_| 1)
            .unwrap();
        assert!(!keys.renew(start, at(300), None, never).unwrap());
        assert!(keys.release(start, true, |_| 1));
        keys.start(start, Hold::Forward(at(350)), |_| 1).unwrap();
        for (key, ms) in [("A", 9), ("D", 61), ("S", 30), ("Q", 20)] {
            assert!(
                keys.renew(
                    at(10),
                    at(360),
                    Some((key, Duration::from_millis(ms))),
                    never
                )
                .is_err()
            );
        }
        assert!(keys.renew(at(10), at(361), None, never).is_err());
        assert!(keys.renew(at(10), at(10), None, never).is_err());
        for ms in (300..=5700).step_by(300) {
            assert!(
                keys.renew(at(ms), at(ms + 350).min(at(6000)), None, never)
                    .unwrap()
            );
        }
        assert!(keys.renew(at(5800), at(6001), None, never).is_err());
        // The worker has not yet observed expiry.
        assert!(!keys.renew(at(6000), at(6200), None, never).unwrap());
        assert!(keys.release(at(6000), false, |_| 1));
        assert!(!keys.renew(at(6001), at(6300), None, never).unwrap());
    }

    #[test]
    fn cancellation_retries_only_the_failed_release_and_never_restores_renewal() {
        let now = Instant::now();
        let until = now + Duration::from_millis(300);
        let turn = Some(("D", Duration::from_millis(30)));
        for failed in [VK_D, VK_W] {
            let mut keys = HeldKeys::default();
            keys.start(now, Hold::Forward(until), |_| 1).unwrap();
            assert!(keys.renew(now, until, turn, |_| 0).is_err());
            assert!(keys.turn.is_none());
            assert!(keys.renew(now, until, turn, |_| 1).unwrap());
            let mut events = vec![];
            assert!(!keys.release(now, true, |batch| {
                let event = key_event(batch);
                events.push(event);
                u32::from(event.0 != failed)
            }));
            assert_eq!(events, [(VK_D, true), (VK_W, true)]);
            assert!(keys.holding());
            assert!(!keys.renew(now, until, None, |_| panic!()).unwrap());
            assert!(keys.release(now, true, |batch| {
                assert_eq!(key_event(batch), (failed, true));
                1
            }));
            assert!(!keys.holding());
        }
    }

    #[test]
    fn click_requires_cursor_at_target_and_cannot_reposition_it() {
        for cursor in [(10, 20), (9, 20), (10, 21)] {
            assert!(on_target(cursor, (10, 20)));
        }
        for cursor in [(8, 20), (10, 22), (12, 21)] {
            assert!(!on_target(cursor, (10, 20)));
        }
        for (right, expected) in [
            (false, [MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP]),
            (true, [MOUSEEVENTF_RIGHTDOWN, MOUSEEVENTF_RIGHTUP]),
        ] {
            let mut calls = 0;
            send_events(&click_events(right), |batch| {
                calls += 1;
                assert_eq!(batch.len(), 2);
                for (event, flags) in batch.iter().zip(expected) {
                    assert_eq!(event.r#type, INPUT_MOUSE);
                    let mouse = unsafe { event.Anonymous.mi };
                    assert_eq!((mouse.dx, mouse.dy, mouse.mouseData), (0, 0, 0));
                    assert_eq!(mouse.dwFlags, flags);
                }
                2
            })
            .unwrap();
            assert_eq!(calls, 1);
        }
    }

    #[test]
    fn input_is_batched_and_only_missing_release_is_retried() {
        let keys = key_events(VK_UP);
        let movement = move_events(123, 456);
        let click = click_events(false);
        let right_click = click_events(true);
        unsafe {
            assert_eq!(keys[0].Anonymous.ki.dwFlags, KEYEVENTF_EXTENDEDKEY);
            assert!(keys[1].Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP));
            assert_eq!(movement[0].Anonymous.mi.dx, 123);
            assert_eq!(movement[0].Anonymous.mi.dy, 456);
            assert_eq!(
                movement[0].Anonymous.mi.dwFlags,
                MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK
            );
        }
        for batch in [&keys[..], &click[..], &right_click[..], &movement[..]] {
            for accepted in 0..=batch.len() {
                let mut calls = Vec::new();
                let result = send_events(batch, |events| {
                    calls.push(events.len());
                    if calls.len() > 1 {
                        assert!(std::ptr::eq(events, &batch[1..]));
                    }
                    if calls.len() == 1 { accepted as u32 } else { 1 }
                });
                assert_eq!(result.is_ok(), accepted == batch.len());
                if batch.len() == 2 && accepted == 1 {
                    assert_eq!(calls, [batch.len(), 1]);
                } else {
                    assert_eq!(calls, [batch.len()]);
                }
            }
        }
    }
}

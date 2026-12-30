mod buffer;
mod control;
mod convert;
mod doctor;
mod inject;
mod ipc;
mod reader;
mod setup;
#[cfg(test)]
mod test_env;
mod trigger;
mod uninstall;
mod update;

use buffer::{BufferEntry, InputBuffer};
use control::{ControlKind, ControlRequest};
use convert::{ConversionPlan, LayoutCtx, plan_conversion};
use inject::{Emitter, Injector};
use ipc::{IpcClient, LayoutBackend};
use reader::Reader;
use std::path::PathBuf;
use std::sync::mpsc;
use std::time::{Duration, Instant};
use trigger::{Gesture, GestureKind, Key, PendingGesture, TimingConfig, TriggerMachine};

const CONTROL_POLL: Duration = Duration::from_millis(100);

fn usage() -> ! {
    eprintln!("usage: niri-punto <command> [options]");
    eprintln!("  run [--input-dir DIR]  start the daemon (single instance)");
    eprintln!(
        "  convert-word-or-switch-layout ask the running daemon to convert the last word, or switch layout"
    );
    eprintln!("  convert-phrase         ask the running daemon to convert the whole phrase");
    eprintln!("  setup [--no-udev] [--dry-run]  register this binary, install unit, udev rule");
    eprintln!("  uninstall [--no-udev] [--dry-run]  remove binary, unit, udev rule, cargo copy");
    eprintln!("  update [--dry-run]              install the released crates.io build and restart");
    eprintln!("  update-dev [--dry-run]          install the freshest main build and restart");
    eprintln!("  doctor                 check devices, permissions, socket, layouts");
    eprintln!("  version                print the daemon version");
    eprintln!("niri binds use the convert-word-or-switch-layout or convert-phrase subcommands.");
    std::process::exit(2);
}

fn version() -> ! {
    println!("niri-punto {}", env!("CARGO_PKG_VERSION"));
    std::process::exit(0);
}

fn apply_plan(
    ipc: &mut impl LayoutBackend,
    injector: &mut impl Emitter,
    plan: &ConversionPlan,
) -> bool {
    if let Err(error) = injector.erase(plan.erase) {
        eprintln!("convert: erase failed: {error}");
        return false;
    }
    if let Err(error) = ipc.switch_to(plan.hop.target) {
        eprintln!("convert: layout switch failed: {error}");
        return false;
    }
    if !wait_for_barrier(ipc, plan.hop.target) {
        return false;
    }
    if let Err(error) = injector.replay(&plan.replay) {
        eprintln!("convert: replay failed: {error}");
        return false;
    }
    true
}

/// When the target is already active the barrier passes without waiting:
/// niri emits no event for staying put.
fn wait_for_barrier(ipc: &mut impl LayoutBackend, target: u8) -> bool {
    if let Ok((current, _, _)) = ipc.current_layout() {
        if current == target {
            return true;
        }
    }
    match ipc.wait_for_layout(target) {
        Ok(()) => true,
        Err(error) => {
            eprintln!("convert: event stream failed ({error}); reconnecting");
            match ipc.recover_barrier(target) {
                Ok(true) => true,
                Ok(false) => {
                    eprintln!("convert: layout {target} not active after reconnect");
                    false
                }
                Err(error) => {
                    eprintln!("convert: event stream recovery failed: {error}");
                    false
                }
            }
        }
    }
}

fn do_switch(ipc: &mut impl LayoutBackend) -> Result<String, String> {
    let (current, count, _) = ipc
        .current_layout()
        .map_err(|error| format!("layout read failed: {error}"))?;
    let hop = (LayoutCtx { current, count })
        .hop()
        .map_err(|error| error.to_string())?;
    ipc.switch_to(hop.target)
        .map_err(|error| format!("layout switch failed: {error}"))?;
    Ok(format!("switched to layout {}", hop.target))
}

fn do_convert(
    entries: &[BufferEntry],
    ipc: &mut impl LayoutBackend,
    injector: &mut impl Emitter,
) -> Result<String, String> {
    let (current, count, _) = ipc
        .current_layout()
        .map_err(|error| format!("layout read failed: {error}"))?;
    let plan = plan_conversion(entries, LayoutCtx { current, count })
        .map_err(|error| format!("skipped ({error})"))?;
    let detail = format!(
        "erase {} then replay after layout {} (from {current})",
        plan.erase, plan.hop.target
    );
    if !apply_plan(ipc, injector, &plan) {
        return Err("erase/switch/replay failed (see daemon log)".to_string());
    }
    Ok(detail)
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    let (command, rest) = match raw.first().map(String::as_str) {
        None | Some("--input-dir") => ("run", raw.as_slice()),
        Some("--version") | Some("-V") => version(),
        Some("run")
        | Some("convert-word-or-switch-layout")
        | Some("convert-phrase")
        | Some("setup")
        | Some("uninstall")
        | Some("update")
        | Some("update-dev")
        | Some("doctor")
        | Some("version") => (raw[0].as_str(), &raw[1..]),
        _ => usage(),
    };
    match command {
        "setup" => {
            let mut options = setup::Options::default();
            for arg in rest {
                match arg.as_str() {
                    "--no-udev" => options.no_udev = true,
                    "--dry-run" => options.dry_run = true,
                    _ => usage(),
                }
            }
            let paths = match setup::resolve() {
                Ok(paths) => paths,
                Err(error) => {
                    eprintln!("setup: {error}");
                    std::process::exit(1);
                }
            };
            std::process::exit(setup::run(options, &paths, &setup::RealRunner));
        }
        "uninstall" => {
            let mut options = setup::Options::default();
            for arg in rest {
                match arg.as_str() {
                    "--no-udev" => options.no_udev = true,
                    "--dry-run" => options.dry_run = true,
                    _ => usage(),
                }
            }
            let paths = match setup::resolve() {
                Ok(paths) => paths,
                Err(error) => {
                    eprintln!("uninstall: {error}");
                    std::process::exit(1);
                }
            };
            std::process::exit(uninstall::run(options, &paths, &setup::RealRunner));
        }
        "doctor" => {
            if !rest.is_empty() {
                usage();
            }
            std::process::exit(doctor::run());
        }
        "update" => {
            let mut options = setup::Options::default();
            for arg in rest {
                match arg.as_str() {
                    "--dry-run" => options.dry_run = true,
                    _ => usage(),
                }
            }
            let paths = match setup::resolve() {
                Ok(paths) => paths,
                Err(error) => {
                    eprintln!("update: {error}");
                    std::process::exit(1);
                }
            };
            std::process::exit(update::run(options, &paths, &setup::RealRunner));
        }
        "update-dev" => {
            let mut options = setup::Options::default();
            for arg in rest {
                match arg.as_str() {
                    "--dry-run" => options.dry_run = true,
                    _ => usage(),
                }
            }
            let paths = match setup::resolve() {
                Ok(paths) => paths,
                Err(error) => {
                    eprintln!("update-dev: {error}");
                    std::process::exit(1);
                }
            };
            std::process::exit(update::run_dev(options, &paths, &setup::RealRunner));
        }
        "version" => {
            if !rest.is_empty() {
                usage();
            }
            version();
        }
        "run" => {
            let mut input_dir = PathBuf::from("/dev/input");
            let mut rest = rest.iter();
            while let Some(arg) = rest.next() {
                match arg.as_str() {
                    "--input-dir" => {
                        input_dir = rest.next().map(PathBuf::from).unwrap_or_else(|| usage());
                    }
                    _ => usage(),
                }
            }
            run(input_dir);
        }
        "convert-word-or-switch-layout" => {
            if !rest.is_empty() {
                usage();
            }
            client(ControlKind::WordOrSwitch);
        }
        "convert-phrase" => {
            if !rest.is_empty() {
                usage();
            }
            client(ControlKind::Phrase);
        }
        _ => usage(),
    }
}

fn client(kind: ControlKind) {
    let path = control::socket_path();
    match control::send(&path, kind) {
        Ok(reply) if reply == "ok" || reply.starts_with("ok ") => {
            println!("{reply}");
        }
        Ok(reply) => {
            eprintln!("{reply}");
            std::process::exit(1);
        }
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    }
}

fn run(input_dir: PathBuf) {
    eprintln!("niri-punto {}", env!("CARGO_PKG_VERSION"));
    let socket_path = control::socket_path();
    let listener = match control::bind(&socket_path) {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("{error}");
            std::process::exit(1);
        }
    };
    eprintln!("control: listening on {}", socket_path.display());
    let (ctrl_tx, ctrl_rx) = mpsc::channel::<ControlRequest>();
    if std::thread::Builder::new()
        .name("control".to_string())
        .spawn(move || {
            for stream in listener.incoming() {
                match stream {
                    Ok(stream) => {
                        control::serve_one(stream, &ctrl_tx);
                    }
                    Err(_) => break,
                }
            }
        })
        .is_err()
    {
        eprintln!("control: listener thread failed; binds will not work");
    }

    let mut injector = match Injector::open() {
        Ok(injector) => injector,
        Err(error) => {
            eprintln!("uinput unavailable (/dev/uinput): {error}");
            let _ = std::fs::remove_file(&socket_path);
            std::process::exit(1);
        }
    };
    let mut ipc = match IpcClient::connect_with_retry() {
        Ok(ipc) => ipc,
        Err(error) => {
            eprintln!("niri IPC unavailable ($NIRI_SOCKET): {error}");
            eprintln!(
                "hint: retries ran out; the systemd unit restarts the daemon as a last resort"
            );
            let _ = std::fs::remove_file(&socket_path);
            std::process::exit(1);
        }
    };

    let mut reader = Reader::open(&input_dir);
    if reader.live_devices().is_empty() {
        eprintln!("warning: no keyboards open; waiting for hotplug");
    }

    let start = Instant::now();
    let mut triggers = TriggerMachine::new();
    triggers.set_tap_action(Some(GestureKind::Word));
    triggers.set_timing(TimingConfig::default());
    triggers.set_binds(Vec::new());
    triggers.set_pair_base(GestureKind::Phrase);
    let mut buffer = InputBuffer::default();
    let mut pending: Option<PendingGesture> = None;
    let mut last_focus: Option<Option<u64>> = None;
    let mut focus_broken = false;

    loop {
        match reader.poll(&input_dir, CONTROL_POLL) {
            reader::Poll::Gone => {
                eprintln!("input: no devices left; waiting for hotplug");
                std::thread::sleep(CONTROL_POLL);
            }
            reader::Poll::Idle => {}
            reader::Poll::Key(raw) => {
                let mut daemon = Daemon {
                    triggers: &mut triggers,
                    buffer: &mut buffer,
                    ipc: &mut ipc,
                    injector: &mut injector,
                };
                note_focus(
                    &mut daemon,
                    &mut last_focus,
                    &mut focus_broken,
                    &mut pending,
                );
                handle_key(raw, &start, &mut daemon, &mut pending);
            }
        }
        while let Ok(request) = ctrl_rx.try_recv() {
            let mut daemon = Daemon {
                triggers: &mut triggers,
                buffer: &mut buffer,
                ipc: &mut ipc,
                injector: &mut injector,
            };
            let now_ms = start.elapsed().as_millis() as u64;
            note_focus(
                &mut daemon,
                &mut last_focus,
                &mut focus_broken,
                &mut pending,
            );
            handle_control(request, now_ms, &mut daemon, &mut pending);
        }
    }
}

fn handle_control(
    request: ControlRequest,
    now_ms: u64,
    daemon: &mut Daemon<impl Emitter, impl LayoutBackend>,
    pending: &mut Option<PendingGesture>,
) {
    let Daemon {
        triggers,
        buffer,
        ipc,
        injector,
    } = daemon;
    if !triggers.modifiers_free() {
        let kind = match request.kind {
            ControlKind::WordOrSwitch => GestureKind::Word,
            ControlKind::Phrase => GestureKind::Phrase,
        };
        let mut staged = triggers.stage(Gesture { kind }, now_ms);
        staged.deferred_control = true;
        *pending = Some(staged);
        eprintln!(
            "control: {} deferred until modifiers release",
            request.kind.as_line().trim()
        );
        let _ = request
            .reply
            .send("ok deferred until modifiers release".to_string());
        return;
    }
    let answer = match request.kind {
        ControlKind::WordOrSwitch => {
            let word = buffer.trailing_word(reader::is_word_boundary).to_vec();
            let result = if word.is_empty() {
                do_switch(&mut **ipc)
            } else {
                do_convert(&word, &mut **ipc, &mut **injector)
            };
            match result {
                Ok(detail) => format!("ok bind-word-or-switch-layout: {detail}"),
                Err(detail) => format!("err bind-word-or-switch-layout: {detail}"),
            }
        }
        ControlKind::Phrase => {
            let phrase = buffer.phrase().to_vec();
            match do_convert(&phrase, &mut **ipc, &mut **injector) {
                Ok(detail) => format!("ok bind-phrase: {detail}"),
                Err(detail) => format!("err bind-phrase: {detail}"),
            }
        }
    };
    eprintln!("control: {} -> {answer}", request.kind.as_line().trim());
    let _ = request.reply.send(answer);
}

struct Daemon<'a, I: Emitter, L: LayoutBackend> {
    triggers: &'a mut TriggerMachine,
    buffer: &'a mut InputBuffer,
    ipc: &'a mut L,
    injector: &'a mut I,
}

fn note_focus(
    daemon: &mut Daemon<impl Emitter, impl LayoutBackend>,
    last_focus: &mut Option<Option<u64>>,
    focus_broken: &mut bool,
    pending: &mut Option<PendingGesture>,
) {
    match daemon.ipc.focused_window_id() {
        Ok(focus) => {
            *focus_broken = false;
            if let Some(old) = last_focus.replace(focus) {
                if old != focus {
                    daemon.buffer.clear();
                    *pending = None;
                    eprintln!("focus: window changed ({old:?} -> {focus:?}), buffer cleared");
                }
            }
        }
        Err(error) => {
            if !*focus_broken {
                *focus_broken = true;
                eprintln!("focus: query failed ({error}); keeping buffer");
            }
        }
    }
}

fn handle_key(
    raw: reader::RawKey,
    start: &Instant,
    daemon: &mut Daemon<impl Emitter, impl LayoutBackend>,
    pending: &mut Option<PendingGesture>,
) {
    handle_key_at(raw, start.elapsed().as_millis() as u64, daemon, pending);
}

fn handle_key_at(
    raw: reader::RawKey,
    now_ms: u64,
    daemon: &mut Daemon<impl Emitter, impl LayoutBackend>,
    pending: &mut Option<PendingGesture>,
) {
    let Daemon {
        triggers,
        buffer,
        ipc,
        injector,
    } = daemon;
    let key = reader::classify(raw.scancode);

    let bind = (raw.value == 1)
        .then(|| triggers.bind(raw.scancode))
        .flatten();
    if let Some(gesture) = bind {
        *pending = Some(triggers.stage(gesture, now_ms));
    } else if reader::is_typing_key(key, raw.value) {
        // The key that triggered a niri bind is not text; keep the buffered
        // word or phrase for the deferred control request.
        let deferred_control = pending
            .as_ref()
            .is_some_and(|pending| pending.deferred_control);
        if !deferred_control {
            *pending = None;
            if triggers.meta_held() {
                // Keep the buffer: this may be the key of a niri bind that
                // runs convert-word-or-switch-layout or convert-phrase via the control socket.
            } else if reader::is_backspace(raw.scancode) {
                if triggers.ctrl_held() {
                    buffer.pop_word(reader::is_word_boundary);
                } else {
                    buffer.pop();
                }
            } else if triggers.ctrl_held()
                && !triggers.shift_held()
                && reader::is_copy_key(raw.scancode)
            {
            } else if reader::is_navigation(raw.scancode) {
                buffer.clear();
                if raw.value == 1 {
                    eprintln!("buffer: cleared (cursor moved)");
                }
            } else if reader::is_function(raw.scancode)
                || reader::is_caps_lock(raw.scancode)
                || triggers.menu_alt_held()
                || triggers.ctrl_held()
            {
                buffer.clear();
                if raw.value == 1 {
                    eprintln!("buffer: cleared (shortcut or action key)");
                }
            } else {
                if raw.value == 1 {
                    if reader::is_reset(raw.scancode) {
                        buffer.clear();
                        eprintln!("buffer: cleared (esc)");
                    } else {
                        buffer.push(reader::buffer_entry_for(
                            raw.scancode,
                            triggers.shift_held(),
                        ));
                    }
                } else {
                    buffer.push(reader::buffer_entry_for(
                        raw.scancode,
                        triggers.shift_held(),
                    ));
                }
            }
        }
    }

    let pressed = raw.value != 0;
    if let Some(gesture) = triggers.key(key, pressed, now_ms) {
        let mut staged = triggers.stage(gesture, now_ms);
        staged.tap = !pressed && matches!(key, Key::MetaLeft | Key::MetaRight);
        *pending = Some(staged);
    }
    let Some(staged) = pending.take() else {
        return;
    };
    if staged.expired(now_ms) {
        eprintln!("convert: gesture expired with modifiers held; tap again");
        return;
    }
    if !staged.ready(now_ms, triggers.modifiers_free()) {
        *pending = Some(staged);
        return;
    }
    match staged.kind {
        GestureKind::Word => {
            if (staged.tap || staged.deferred_control)
                && buffer.trailing_word(reader::is_word_boundary).is_empty()
            {
                match do_switch(&mut **ipc) {
                    Ok(detail) => eprintln!("tap: no text, {detail}"),
                    Err(detail) => eprintln!("tap: {detail}"),
                }
                return;
            }
            let word = buffer.trailing_word(reader::is_word_boundary).to_vec();
            match do_convert(&word, &mut **ipc, &mut **injector) {
                Ok(detail) => {
                    eprintln!("convert: {detail}");
                }
                Err(detail) => eprintln!("convert: {detail}"),
            }
        }
        GestureKind::Phrase => {
            let phrase = buffer.phrase().to_vec();
            match do_convert(&phrase, &mut **ipc, &mut **injector) {
                Ok(detail) => eprintln!("phrase: {detail}"),
                Err(detail) => eprintln!("phrase: {detail}"),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::buffer::BufferEntry;
    use crate::trigger::{Bind, ModSet};
    use evdev::KeyCode;
    use std::io;

    #[derive(Default)]
    struct FakeEmitter {
        erases: Vec<usize>,
        replays: Vec<Vec<BufferEntry>>,
        fail_erase: bool,
        fail_replay: bool,
    }

    impl Emitter for FakeEmitter {
        fn erase(&mut self, count: usize) -> io::Result<()> {
            if self.fail_erase {
                return Err(io::Error::other("erase broke"));
            }
            self.erases.push(count);
            Ok(())
        }

        fn replay(&mut self, entries: &[BufferEntry]) -> io::Result<()> {
            if self.fail_replay {
                return Err(io::Error::other("replay broke"));
            }
            self.replays.push(entries.to_vec());
            Ok(())
        }
    }

    struct FakeLayouts {
        current: u8,
        count: usize,
        names: Vec<String>,
        switches: Vec<u8>,
        wait_calls: usize,
        stream_dead: bool,
        focus: Option<u64>,
        focus_err: bool,
        fail_current: bool,
        fail_switch: bool,
        sticky_switch: bool,
    }

    impl LayoutBackend for FakeLayouts {
        fn current_layout(&mut self) -> io::Result<(u8, usize, Vec<String>)> {
            if self.fail_current {
                return Err(io::Error::other("layout read dead"));
            }
            Ok((self.current, self.count, self.names.clone()))
        }

        fn switch_to(&mut self, index: u8) -> io::Result<()> {
            if self.fail_switch {
                return Err(io::Error::other("switch dead"));
            }
            self.switches.push(index);
            if !self.sticky_switch {
                self.current = index;
            }
            Ok(())
        }

        fn wait_for_layout(&mut self, _target: u8) -> io::Result<()> {
            self.wait_calls += 1;
            if self.stream_dead {
                return Err(io::Error::other("stream dead"));
            }
            Ok(())
        }

        fn recover_barrier(&mut self, target: u8) -> io::Result<bool> {
            if self.stream_dead {
                return Err(io::Error::other("stream dead"));
            }
            Ok(self.current == target)
        }

        fn focused_window_id(&mut self) -> io::Result<Option<u64>> {
            if self.focus_err {
                return Err(io::Error::other("focus query dead"));
            }
            Ok(self.focus)
        }
    }

    const T: u64 = 10_000;
    const SHIFT: u16 = KeyCode::KEY_LEFTSHIFT.code();
    const SHIFT_RIGHT: u16 = KeyCode::KEY_RIGHTSHIFT.code();
    const CTRL: u16 = KeyCode::KEY_LEFTCTRL.code();
    const BACKSPACE: u16 = KeyCode::KEY_BACKSPACE.code();
    const LEFT: u16 = KeyCode::KEY_LEFT.code();
    const FN: u16 = KeyCode::KEY_FN.code();
    const ALT: u16 = KeyCode::KEY_LEFTALT.code();
    const ALTGR: u16 = KeyCode::KEY_RIGHTALT.code();
    const CAPS: u16 = KeyCode::KEY_CAPSLOCK.code();
    const F5: u16 = KeyCode::KEY_F5.code();
    const KEY_A: u16 = KeyCode::KEY_A.code();
    const KEY_C: u16 = KeyCode::KEY_C.code();
    const KEY_X: u16 = KeyCode::KEY_X.code();
    const KEY_V: u16 = KeyCode::KEY_V.code();
    const KEY_L: u16 = KeyCode::KEY_L.code();
    const SUPER: u16 = KeyCode::KEY_LEFTMETA.code();
    const WORD: [u16; 6] = [34, 35, 32, 48, 49, 20];

    struct Harness {
        triggers: TriggerMachine,
        buffer: InputBuffer,
        ipc: FakeLayouts,
        injector: FakeEmitter,
        pending: Option<PendingGesture>,
        now: u64,
        last_focus: Option<Option<u64>>,
        focus_broken: bool,
    }

    impl Harness {
        fn new() -> Self {
            Self {
                triggers: TriggerMachine::new(),
                buffer: InputBuffer::default(),
                ipc: FakeLayouts {
                    current: 0,
                    count: 2,
                    names: ["us", "ru"].iter().map(|name| name.to_string()).collect(),
                    switches: Vec::new(),
                    wait_calls: 0,
                    stream_dead: false,
                    focus: Some(7),
                    focus_err: false,
                    fail_current: false,
                    fail_switch: false,
                    sticky_switch: false,
                },
                injector: FakeEmitter::default(),
                pending: None,
                now: T,
                last_focus: None,
                focus_broken: false,
            }
        }

        fn key(&mut self, scancode: u16, value: i32) {
            let raw = reader::RawKey { scancode, value };
            let mut daemon = Daemon {
                triggers: &mut self.triggers,
                buffer: &mut self.buffer,
                ipc: &mut self.ipc,
                injector: &mut self.injector,
            };
            handle_key_at(raw, self.now, &mut daemon, &mut self.pending);
        }

        fn check_focus(&mut self) {
            let mut daemon = Daemon {
                triggers: &mut self.triggers,
                buffer: &mut self.buffer,
                ipc: &mut self.ipc,
                injector: &mut self.injector,
            };
            note_focus(
                &mut daemon,
                &mut self.last_focus,
                &mut self.focus_broken,
                &mut self.pending,
            );
        }

        fn at(&mut self, now: u64, scancode: u16, value: i32) {
            self.now = now;
            self.key(scancode, value);
        }

        fn tap(&mut self, now: u64, scancode: u16) {
            self.at(now, scancode, 1);
            self.at(now + 10, scancode, 0);
        }

        fn type_word(&mut self, start: u64) {
            for (i, code) in WORD.iter().enumerate() {
                let t = start + (i as u64) * 20;
                self.at(t, *code, 1);
                self.at(t + 10, *code, 0);
            }
        }

        fn type_codes(&mut self, start: u64, codes: &[u16]) {
            for (i, code) in codes.iter().enumerate() {
                let t = start + (i as u64) * 20;
                self.at(t, *code, 1);
                self.at(t + 10, *code, 0);
            }
        }

        fn double_shift(&mut self, t: u64) {
            self.at(t, SHIFT, 1);
            self.at(t + 50, SHIFT, 0);
            self.at(t + 150, SHIFT, 1);
            self.at(t + 200, SHIFT, 0);
        }
    }

    #[test]
    fn barrier_already_at_target_skips_the_event_stream() {
        let mut h = Harness::new();
        h.ipc.stream_dead = true;
        assert!(wait_for_barrier(&mut h.ipc, 0));
        assert_eq!(h.ipc.wait_calls, 0);
    }

    #[test]
    fn barrier_real_switch_still_waits_on_the_stream() {
        let mut h = Harness::new();
        assert!(wait_for_barrier(&mut h.ipc, 1));
        assert_eq!(h.ipc.wait_calls, 1);
    }

    #[test]
    fn focus_change_clears_buffer_and_drops_pending() {
        use crate::trigger::{Gesture, GestureKind};

        let mut h = Harness::new();
        h.type_word(T);
        h.check_focus();
        assert!(!h.buffer.phrase().is_empty());
        h.double_shift(T + 500);
        h.pending = Some(h.triggers.stage(
            Gesture {
                kind: GestureKind::Word,
            },
            h.now,
        ));
        h.check_focus();
        assert!(!h.buffer.phrase().is_empty());
        assert!(h.pending.is_some());
        h.ipc.focus = Some(99);
        h.check_focus();
        assert!(h.buffer.phrase().is_empty());
        assert!(h.pending.is_none());
    }

    #[test]
    fn focus_query_error_keeps_buffer_until_recovery() {
        let mut h = Harness::new();
        h.type_word(T);
        h.check_focus();
        h.ipc.focus_err = true;
        h.check_focus();
        assert!(!h.buffer.phrase().is_empty());
        h.ipc.focus_err = false;
        h.check_focus();
        assert!(!h.buffer.phrase().is_empty());
    }

    #[test]
    fn word_gesture_erases_switches_and_replays() {
        let mut h = Harness::new();
        h.type_word(T);
        h.double_shift(T + 500);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
        assert_eq!(h.injector.replays.len(), 1);
        assert_eq!(
            h.injector.replays[0]
                .iter()
                .map(|e| e.scancode)
                .collect::<Vec<_>>(),
            WORD.to_vec()
        );
    }

    #[test]
    fn backspace_then_retype_converts_only_retyped_word() {
        let mut h = Harness::new();
        h.tap(T, 38);
        h.tap(T + 100, BACKSPACE);
        assert!(h.buffer.phrase().is_empty());
        h.type_codes(T + 200, &[34, 23, 20]);
        h.double_shift(T + 800);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![3]);
        assert_eq!(
            h.injector.replays[0]
                .iter()
                .map(|e| e.scancode)
                .collect::<Vec<_>>(),
            vec![34, 23, 20]
        );
    }

    #[test]
    fn backspace_autorepeat_pops_one_entry_per_repeat() {
        let mut h = Harness::new();
        h.type_codes(T, &[30, 48, 31, 32]);
        h.at(T + 500, BACKSPACE, 1);
        h.at(T + 510, BACKSPACE, 0);
        h.at(T + 520, BACKSPACE, 2);
        h.at(T + 530, BACKSPACE, 2);
        let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
        assert_eq!(codes, vec![30]);
    }

    #[test]
    fn ctrl_backspace_drops_the_trailing_word() {
        let mut h = Harness::new();
        h.type_codes(T, &[30, 48, 57, 31, 32]);
        h.at(T + 500, CTRL, 1);
        h.at(T + 520, BACKSPACE, 1);
        h.at(T + 530, BACKSPACE, 0);
        h.at(T + 540, CTRL, 0);
        let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
        assert_eq!(codes, vec![30, 48, 57]);
        h.double_shift(T + 900);
        assert!(h.injector.erases.is_empty());
        assert!(h.ipc.switches.is_empty());
    }

    #[test]
    fn arrow_clears_the_buffer() {
        let mut h = Harness::new();
        h.type_word(T);
        assert!(!h.buffer.phrase().is_empty());
        h.tap(T + 500, LEFT);
        assert!(h.buffer.phrase().is_empty());
    }

    #[test]
    fn fn_press_neither_records_nor_breaks_the_gesture() {
        let mut h = Harness::new();
        h.type_word(T);
        h.tap(T + 500, FN);
        let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
        assert_eq!(codes, WORD.to_vec());
        h.double_shift(T + 800);
        assert_eq!(h.injector.erases, vec![6]);
        assert_eq!(
            h.injector.replays[0]
                .iter()
                .map(|e| e.scancode)
                .collect::<Vec<_>>(),
            WORD.to_vec()
        );
    }

    #[test]
    fn ctrl_select_cut_and_paste_clear_the_buffer() {
        for key in [KEY_A, KEY_X, KEY_V] {
            let mut h = Harness::new();
            h.type_word(T);
            h.at(T + 500, CTRL, 1);
            h.tap(T + 520, key);
            h.at(T + 540, CTRL, 0);
            assert!(h.buffer.phrase().is_empty(), "key {key}");
            h.double_shift(T + 900);
            assert!(h.injector.erases.is_empty(), "key {key}");
        }
    }

    #[test]
    fn ctrl_copy_keeps_the_buffer() {
        for key in [KEY_C, KeyCode::KEY_INSERT.code()] {
            let mut h = Harness::new();
            h.type_word(T);
            h.at(T + 500, CTRL, 1);
            h.tap(T + 520, key);
            h.at(T + 540, CTRL, 0);
            let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
            assert_eq!(codes, WORD.to_vec(), "key {key}");
            h.double_shift(T + 900);
            assert_eq!(h.injector.erases, vec![6], "key {key}");
        }
    }

    #[test]
    fn function_and_caps_lock_clear_the_buffer() {
        for key in [F5, CAPS] {
            let mut h = Harness::new();
            h.type_word(T);
            h.tap(T + 500, key);
            assert!(h.buffer.phrase().is_empty(), "key {key}");
        }
    }

    #[test]
    fn alt_letter_clears_but_altgr_letter_records() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, ALT, 1);
        h.tap(T + 520, KEY_A);
        h.at(T + 540, ALT, 0);
        assert!(h.buffer.phrase().is_empty());

        let mut h = Harness::new();
        h.at(T, ALTGR, 1);
        h.tap(T + 20, KEY_A);
        h.at(T + 40, ALTGR, 0);
        let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
        assert_eq!(codes, vec![KEY_A]);
    }

    #[test]
    fn meta_keys_keep_buffer_without_gesturing() {
        for key in [KEY_L, F5, LEFT] {
            let mut h = Harness::new();
            h.type_word(T);
            h.at(T + 500, SUPER, 1);
            h.tap(T + 520, key);
            h.at(T + 540, SUPER, 0);
            let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
            assert_eq!(codes, WORD.to_vec(), "key {key}");
            assert!(h.injector.erases.is_empty(), "key {key}");
            assert!(h.ipc.switches.is_empty(), "key {key}");
        }
    }

    #[test]
    fn repeated_gesture_cycles_layouts() {
        let mut h = Harness::new();
        h.type_word(T);
        h.double_shift(T + 500);
        h.double_shift(T + 900);
        assert_eq!(h.ipc.switches, vec![1, 0]);
        assert_eq!(h.injector.erases, vec![6, 6]);
        assert_eq!(h.injector.replays.len(), 2);
    }

    #[test]
    fn typing_between_converts_fresh_from_current_layout() {
        let mut h = Harness::new();
        h.type_word(T);
        h.double_shift(T + 500);
        h.tap(T + 900, 30);
        h.double_shift(T + 1100);
        assert_eq!(h.ipc.switches, vec![1, 0]);
        assert_eq!(h.injector.erases, vec![6, 7]);
    }

    #[test]
    fn empty_word_converts_nothing() {
        let mut h = Harness::new();
        h.double_shift(T);
        assert!(h.ipc.switches.is_empty());
        assert!(h.injector.erases.is_empty());
        assert!(h.injector.replays.is_empty());
    }

    #[test]
    fn ctrl_double_shift_converts_word() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, CTRL, 1);
        h.at(T + 550, SHIFT, 1);
        h.at(T + 600, SHIFT, 0);
        h.at(T + 700, SHIFT, 1);
        h.at(T + 750, SHIFT, 0);
        assert!(h.ipc.switches.is_empty());
        h.at(T + 800, CTRL, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
        assert_eq!(h.injector.replays.len(), 1);
    }

    #[test]
    fn bind_word_while_super_held_defers_until_release() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, SUPER, 1);
        h.at(T + 510, 38, 1);
        let now = h.now;
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_control(
                ControlRequest {
                    kind: ControlKind::WordOrSwitch,
                    reply: tx,
                },
                now,
                &mut daemon,
                &mut h.pending,
            );
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "ok deferred until modifiers release"
        );
        assert!(
            h.injector.erases.is_empty(),
            "replayed while Mod held: {:?}",
            h.injector.erases
        );
        assert!(h.ipc.switches.is_empty());
        h.at(T + 520, 38, 0);
        h.at(T + 600, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
    }

    fn mod_l(m: &mut TriggerMachine) {
        m.set_binds(vec![Bind {
            mods: ModSet {
                meta: true,
                ..Default::default()
            },
            scancode: 38,
            kind: GestureKind::Word,
        }]);
    }

    #[test]
    fn mod_shift_chord_does_nothing() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, SUPER, 1);
        h.at(T + 550, SHIFT, 1);
        assert!(h.ipc.switches.is_empty());
        h.at(T + 600, SHIFT, 0);
        assert!(h.ipc.switches.is_empty());
        h.at(T + 650, SUPER, 0);
        assert!(h.ipc.switches.is_empty());
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn bind_converts_word_with_exact_scope() {
        let mut h = Harness::new();
        mod_l(&mut h.triggers);
        h.type_word(T);
        h.at(T + 500, SUPER, 1);
        h.at(T + 550, 38, 1);
        h.at(T + 560, 38, 0);
        assert!(h.ipc.switches.is_empty());
        h.at(T + 600, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
    }

    #[test]
    fn repeated_bind_cycles_layouts() {
        let mut h = Harness::new();
        mod_l(&mut h.triggers);
        h.type_word(T);
        h.at(T + 500, SUPER, 1);
        h.at(T + 550, 38, 1);
        h.at(T + 560, 38, 0);
        h.at(T + 600, SUPER, 0);
        h.at(T + 900, SUPER, 1);
        h.at(T + 950, 38, 1);
        h.at(T + 960, 38, 0);
        h.at(T + 1000, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1, 0]);
        assert_eq!(h.injector.erases, vec![6, 6]);
    }

    #[test]
    fn empty_tap_cycles_two_layouts() {
        let mut h = Harness::new();
        h.at(T, SUPER, 1);
        h.at(T + 100, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert!(h.injector.erases.is_empty());
        h.at(T + 500, SUPER, 1);
        h.at(T + 600, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1, 0]);
    }

    #[test]
    fn single_layout_tap_and_conversion_do_nothing() {
        let mut h = Harness::new();
        h.ipc.count = 1;
        h.ipc.names = vec!["us".to_string()];
        h.at(T, SUPER, 1);
        h.at(T + 100, SUPER, 0);
        h.type_word(T + 400);
        h.double_shift(T + 900);
        assert!(h.ipc.switches.is_empty());
        assert!(h.injector.erases.is_empty());
        assert!(h.injector.replays.is_empty());
    }

    #[test]
    fn no_layouts_tap_and_conversion_do_nothing() {
        let mut h = Harness::new();
        h.ipc.count = 0;
        h.ipc.names.clear();
        h.at(T, SUPER, 1);
        h.at(T + 100, SUPER, 0);
        h.type_word(T + 400);
        h.double_shift(T + 900);
        assert!(h.ipc.switches.is_empty());
        assert!(h.injector.erases.is_empty());
        assert!(h.injector.replays.is_empty());
    }

    #[test]
    fn empty_tap_cycles_four_layouts() {
        let mut h = Harness::new();
        h.ipc.count = 4;
        h.ipc.names = ["us", "ru", "de", "fr"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        for i in 0..4 {
            h.at(T + i * 400, SUPER, 1);
            h.at(T + i * 400 + 100, SUPER, 0);
        }
        assert_eq!(h.ipc.switches, vec![1, 2, 3, 0]);
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn tap_with_trailing_space_toggles_without_erasing() {
        let mut h = Harness::new();
        h.tap(T, KeyCode::KEY_SPACE.code());
        h.at(T + 500, SUPER, 1);
        h.at(T + 600, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn tap_after_word_space_toggles_without_erasing() {
        let mut h = Harness::new();
        h.type_word(T);
        h.tap(T + 500, KeyCode::KEY_SPACE.code());
        h.at(T + 800, SUPER, 1);
        h.at(T + 900, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn phrase_after_word_space_still_converts() {
        let mut h = Harness::new();
        h.type_word(T);
        h.tap(T + 500, KeyCode::KEY_SPACE.code());
        h.at(T + 800, SHIFT, 1);
        h.at(T + 850, SHIFT_RIGHT, 1);
        h.at(T + 900, SHIFT_RIGHT, 0);
        assert!(h.ipc.switches.is_empty());
        h.at(T + 950, SHIFT, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![7]);
    }

    #[test]
    fn mod_tap_converts_word() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, SUPER, 1);
        h.at(T + 600, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
        assert_eq!(h.injector.replays.len(), 1);
    }

    #[test]
    fn repeated_mod_tap_cycles_layouts() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, SUPER, 1);
        h.at(T + 600, SUPER, 0);
        h.at(T + 900, SUPER, 1);
        h.at(T + 1000, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1, 0]);
        assert_eq!(h.injector.erases, vec![6, 6]);
    }

    #[test]
    fn repeated_mod_tap_cycles_four_layouts() {
        let mut h = Harness::new();
        h.ipc.count = 4;
        h.ipc.names = ["us", "ru", "de", "fr"]
            .iter()
            .map(|name| name.to_string())
            .collect();
        h.type_word(T);
        for i in 0..4 {
            h.at(T + 500 + i * 400, SUPER, 1);
            h.at(T + 600 + i * 400, SUPER, 0);
        }
        assert_eq!(h.ipc.switches, vec![1, 2, 3, 0]);
        assert_eq!(h.injector.erases, vec![6, 6, 6, 6]);
        assert_eq!(h.injector.replays.len(), 4);
    }

    #[test]
    fn held_shift_double_shift_converts_phrase() {
        let mut h = Harness::new();
        h.type_word(T);
        h.at(T + 500, SHIFT, 1);
        h.at(T + 550, SHIFT_RIGHT, 1);
        h.at(T + 600, SHIFT_RIGHT, 0);
        assert!(h.ipc.switches.is_empty());
        h.at(T + 650, SHIFT, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
    }

    #[test]
    fn apply_plan_reports_erase_failure() {
        let mut h = Harness::new();
        h.type_word(T);
        h.injector.fail_erase = true;
        let word = h.buffer.trailing_word(reader::is_word_boundary).to_vec();
        let plan = plan_conversion(
            &word,
            LayoutCtx {
                current: h.ipc.current,
                count: h.ipc.count,
            },
        )
        .unwrap();
        assert!(!apply_plan(&mut h.ipc, &mut h.injector, &plan));
        assert!(h.ipc.switches.is_empty());
    }

    #[test]
    fn apply_plan_reports_switch_failure() {
        let mut h = Harness::new();
        h.type_word(T);
        h.ipc.fail_switch = true;
        let word = h.buffer.trailing_word(reader::is_word_boundary).to_vec();
        let plan = plan_conversion(
            &word,
            LayoutCtx {
                current: h.ipc.current,
                count: h.ipc.count,
            },
        )
        .unwrap();
        assert!(!apply_plan(&mut h.ipc, &mut h.injector, &plan));
        assert_eq!(h.injector.erases, vec![6]);
        assert!(h.injector.replays.is_empty());
    }

    #[test]
    fn apply_plan_reports_replay_failure() {
        let mut h = Harness::new();
        h.type_word(T);
        h.injector.fail_replay = true;
        let word = h.buffer.trailing_word(reader::is_word_boundary).to_vec();
        let plan = plan_conversion(
            &word,
            LayoutCtx {
                current: h.ipc.current,
                count: h.ipc.count,
            },
        )
        .unwrap();
        assert!(!apply_plan(&mut h.ipc, &mut h.injector, &plan));
        assert_eq!(h.ipc.switches, vec![1]);
    }

    #[test]
    fn apply_plan_reports_barrier_failure() {
        let mut h = Harness::new();
        h.type_word(T);
        h.ipc.stream_dead = true;
        h.ipc.sticky_switch = true;
        h.ipc.fail_current = true;
        let word = h.buffer.trailing_word(reader::is_word_boundary).to_vec();
        let plan = plan_conversion(
            &word,
            LayoutCtx {
                current: h.ipc.current,
                count: h.ipc.count,
            },
        )
        .unwrap();
        assert!(plan.hop.target != h.ipc.current);
        assert!(!apply_plan(&mut h.ipc, &mut h.injector, &plan));
    }

    struct BarrierLayouts {
        current: u8,
        recover: io::Result<bool>,
        wait_calls: usize,
    }

    impl LayoutBackend for BarrierLayouts {
        fn current_layout(&mut self) -> io::Result<(u8, usize, Vec<String>)> {
            Ok((self.current, 2, vec!["us".to_string(), "ru".to_string()]))
        }
        fn switch_to(&mut self, index: u8) -> io::Result<()> {
            self.current = index;
            Ok(())
        }
        fn wait_for_layout(&mut self, _target: u8) -> io::Result<()> {
            self.wait_calls += 1;
            Err(io::Error::other("stream dead"))
        }
        fn recover_barrier(&mut self, _target: u8) -> io::Result<bool> {
            match &self.recover {
                Ok(value) => Ok(*value),
                Err(_) => Err(io::Error::other("reconnect dead")),
            }
        }
        fn focused_window_id(&mut self) -> io::Result<Option<u64>> {
            Ok(None)
        }
    }

    #[test]
    fn barrier_recovers_without_reconnect_when_already_there() {
        let mut ipc = BarrierLayouts {
            current: 0,
            recover: Ok(true),
            wait_calls: 0,
        };
        assert!(wait_for_barrier(&mut ipc, 1));
        assert_eq!(ipc.wait_calls, 1);
    }

    #[test]
    fn barrier_reports_reconnect_failure() {
        let mut ipc = BarrierLayouts {
            current: 0,
            recover: Err(io::Error::other("dead")),
            wait_calls: 0,
        };
        assert!(!wait_for_barrier(&mut ipc, 1));
    }

    #[test]
    fn barrier_reports_layout_missing_after_reconnect() {
        let mut ipc = BarrierLayouts {
            current: 0,
            recover: Ok(false),
            wait_calls: 0,
        };
        assert!(!wait_for_barrier(&mut ipc, 1));
    }

    #[test]
    fn barrier_layouts_report_switch_and_focus() {
        let mut ipc = BarrierLayouts {
            current: 0,
            recover: Ok(true),
            wait_calls: 0,
        };
        ipc.switch_to(1).unwrap();
        assert_eq!(ipc.current_layout().unwrap().0, 1);
        assert_eq!(ipc.focused_window_id().unwrap(), None);
    }

    #[test]
    fn fake_layouts_recover_mirrors_stream_state() {
        let mut h = Harness::new();
        assert!(h.ipc.recover_barrier(0).unwrap());
        h.ipc.stream_dead = true;
        assert!(h.ipc.recover_barrier(1).is_err());
    }

    #[test]
    fn empty_phrase_reports_nothing_to_convert() {
        let mut h = Harness::new();
        h.at(T, SHIFT, 1);
        h.at(T + 50, SHIFT_RIGHT, 1);
        h.at(T + 100, SHIFT_RIGHT, 0);
        h.at(T + 150, SHIFT, 0);
        assert!(h.ipc.switches.is_empty());
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn convert_reports_layout_read_failure() {
        let mut h = Harness::new();
        h.type_word(T);
        h.ipc.fail_current = true;
        let word = h.buffer.trailing_word(reader::is_word_boundary).to_vec();
        let mut injector = FakeEmitter::default();
        assert!(
            do_convert(&word, &mut h.ipc, &mut injector)
                .unwrap_err()
                .contains("layout read failed")
        );
    }

    #[test]
    fn convert_reports_failed_apply() {
        let mut h = Harness::new();
        h.type_word(T);
        h.injector.fail_erase = true;
        let word = h.buffer.trailing_word(reader::is_word_boundary).to_vec();
        assert!(do_convert(&word, &mut h.ipc, &mut h.injector).is_err());
    }

    #[test]
    fn control_word_or_switch_converts_immediately_when_free() {
        let mut h = Harness::new();
        h.type_word(T);
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_control(
                ControlRequest {
                    kind: ControlKind::WordOrSwitch,
                    reply: tx,
                },
                h.now,
                &mut daemon,
                &mut h.pending,
            );
        }
        let answer = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            answer.starts_with("ok bind-word-or-switch-layout"),
            "{answer}"
        );
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![6]);
    }

    #[test]
    fn control_phrase_converts_full_buffer() {
        let mut h = Harness::new();
        h.type_word(T);
        h.tap(T + 200, KeyCode::KEY_SPACE.code());
        h.type_word(T + 400);
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_control(
                ControlRequest {
                    kind: ControlKind::Phrase,
                    reply: tx,
                },
                h.now,
                &mut daemon,
                &mut h.pending,
            );
        }
        let answer = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(answer.starts_with("ok bind-phrase"), "{answer}");
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![13]);
        assert_eq!(h.injector.replays.len(), 1);
    }

    #[test]
    fn control_phrase_while_modifiers_held_converts_whole_phrase_on_release() {
        let mut h = Harness::new();
        h.type_word(T);
        h.tap(T + 200, KeyCode::KEY_SPACE.code());
        h.type_word(T + 400);
        h.at(T + 700, SUPER, 1);
        h.at(T + 710, 38, 1);
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_control(
                ControlRequest {
                    kind: ControlKind::Phrase,
                    reply: tx,
                },
                h.now,
                &mut daemon,
                &mut h.pending,
            );
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "ok deferred until modifiers release"
        );
        assert!(h.ipc.switches.is_empty());
        h.at(T + 720, 38, 0);
        h.at(T + 750, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert_eq!(h.injector.erases, vec![13]);
    }

    #[test]
    fn control_word_or_switch_switches_layout_when_empty() {
        let mut h = Harness::new();
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_control(
                ControlRequest {
                    kind: ControlKind::WordOrSwitch,
                    reply: tx,
                },
                h.now,
                &mut daemon,
                &mut h.pending,
            );
        }
        let answer = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert!(
            answer.starts_with("ok bind-word-or-switch-layout"),
            "{answer}"
        );
        assert_eq!(h.ipc.switches, vec![1]);
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn control_word_or_switch_while_modifiers_held_switches_on_release() {
        let mut h = Harness::new();
        h.at(T, SUPER, 1);
        let now = h.now;
        let (tx, rx) = std::sync::mpsc::channel();
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_control(
                ControlRequest {
                    kind: ControlKind::WordOrSwitch,
                    reply: tx,
                },
                now,
                &mut daemon,
                &mut h.pending,
            );
        }
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            "ok deferred until modifiers release"
        );
        assert!(h.ipc.switches.is_empty());
        h.at(T + 50, SUPER, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn repeat_keystroke_records_one_entry() {
        let mut h = Harness::new();
        h.at(T, KEY_A, 2);
        let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
        assert_eq!(codes, vec![KEY_A]);
    }

    #[test]
    fn esc_clears_the_buffer() {
        let mut h = Harness::new();
        h.type_word(T);
        assert!(!h.buffer.phrase().is_empty());
        h.tap(T + 500, KeyCode::KEY_ESC.code());
        assert!(h.buffer.phrase().is_empty());
    }

    #[test]
    fn expired_gesture_is_dropped() {
        use crate::trigger::{Gesture, GestureKind};
        let mut h = Harness::new();
        h.type_word(T);
        h.pending = Some(h.triggers.stage(
            Gesture {
                kind: GestureKind::Word,
            },
            h.now,
        ));
        h.now += 5000;
        h.at(h.now, SHIFT, 1);
        assert!(h.ipc.switches.is_empty());
        assert!(h.pending.is_none());
    }

    #[test]
    fn tap_switch_failure_is_tolerated() {
        let mut h = Harness::new();
        h.ipc.fail_switch = true;
        h.at(T, SUPER, 1);
        h.at(T + 100, SUPER, 0);
        assert!(h.ipc.switches.is_empty());
        assert!(h.injector.erases.is_empty());
    }

    #[test]
    fn tap_layout_read_failure_is_tolerated() {
        let mut h = Harness::new();
        h.ipc.fail_current = true;
        h.at(T, SUPER, 1);
        h.at(T + 100, SUPER, 0);
        assert!(h.ipc.switches.is_empty());
    }

    #[test]
    fn repeated_phrase_gesture_cycles_layouts() {
        let mut h = Harness::new();
        h.triggers.set_pair_base(GestureKind::Phrase);
        h.type_word(T);
        h.at(T + 500, SHIFT, 1);
        h.at(T + 550, SHIFT_RIGHT, 1);
        h.at(T + 600, SHIFT_RIGHT, 0);
        h.at(T + 650, SHIFT, 0);
        assert_eq!(h.ipc.switches, vec![1]);
        h.at(T + 900, SHIFT, 1);
        h.at(T + 950, SHIFT_RIGHT, 1);
        h.at(T + 1000, SHIFT_RIGHT, 0);
        h.at(T + 1050, SHIFT, 0);
        assert_eq!(h.ipc.switches, vec![1, 0]);
        assert_eq!(h.injector.erases, vec![6, 6]);
    }

    #[test]
    fn repeated_focus_error_stays_quiet() {
        let mut h = Harness::new();
        h.type_word(T);
        h.check_focus();
        h.ipc.focus_err = true;
        h.check_focus();
        assert!(h.focus_broken);
        h.check_focus();
        assert!(h.focus_broken);
        assert!(!h.buffer.phrase().is_empty());
    }

    #[test]
    fn handle_key_routes_through_the_timed_entry() {
        let mut h = Harness::new();
        let start = Instant::now();
        let raw = reader::RawKey {
            scancode: KEY_A,
            value: 1,
        };
        {
            let mut daemon = Daemon {
                triggers: &mut h.triggers,
                buffer: &mut h.buffer,
                ipc: &mut h.ipc,
                injector: &mut h.injector,
            };
            handle_key(raw, &start, &mut daemon, &mut h.pending);
        }
        let codes: Vec<u16> = h.buffer.phrase().iter().map(|e| e.scancode).collect();
        assert_eq!(codes, vec![KEY_A]);
    }
}

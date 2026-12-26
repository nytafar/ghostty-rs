//! A surface whose program runs elsewhere (`RtSurface::external_io`, gjetr):
//! no pty and no child. The embedder feeds the program's output on the main
//! thread and gets what the terminal writes, told apart by who wrote it.

// These drive the real surface over a headless OpenGL context; the Apple targets render
// with Metal.
#![cfg(not(target_vendor = "apple"))]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::{
    cell::RefCell,
    rc::Rc,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use ghostty_apprt::{
    action::{Action, Target},
    runtime_api::{CoreApp, ExternalIo, RtApp, RtSurface, SurfaceId, Waker, WriteOrigin},
    structs::{Clipboard, ClipboardRequest, ContentScale, CursorPos, SurfaceSize},
};
use ghostty_config::config::Config;
use ghostty_core::{App, Surface};
use ghostty_input::{Key, KeyEvent, Mods, key::Action as KeyAction};
use ghostty_renderer::headless::Headless;

struct NopWaker;
impl Waker for NopWaker {
    fn wake(&self) {}
}

#[derive(Default)]
struct Sink(Mutex<Vec<(WriteOrigin, Vec<u8>)>>, Mutex<Vec<u64>>);
impl ExternalIo for Sink {
    fn write(&self, data: &[u8], origin: WriteOrigin) {
        let mut all = self.0.lock().unwrap();
        // Adjacent writes of the same origin read as one.
        match all.last_mut() {
            Some((o, d)) if *o == origin => d.extend_from_slice(data),
            _ => all.push((origin, data.to_vec())),
        }
    }
    fn fence(&self, token: u64) {
        // Where in the writes the fence fell: how many bytes came before it.
        let before = self.0.lock().unwrap().iter().map(|(_, d)| d.len() as u64).sum::<u64>();
        self.1.lock().unwrap().extend([token, before]);
    }
}

/// Run `f`, failing the test (the whole process) if it has not returned in
/// `secs`: a feed that waits on itself must fail, not hang.
fn within<T>(secs: u64, what: &str, f: impl FnOnce() -> T) -> T {
    let (done, wait) = std::sync::mpsc::channel::<()>();
    let what = what.to_owned();
    let dog = std::thread::spawn(move || {
        if wait.recv_timeout(Duration::from_secs(secs)).is_err() {
            eprintln!("hung: {what}");
            std::process::abort();
        }
    });
    let out = f();
    done.send(()).unwrap();
    dog.join().unwrap();
    out
}

struct Rt {
    gl: Rc<Headless>,
    sink: Arc<Sink>,
    title: RefCell<Option<String>>,
    /// Every title, in the order it came.
    titles: RefCell<Vec<String>>,
}
impl RtApp for Rt {
    fn perform_action(&self, _t: Target<SurfaceId>, a: Action) -> bool {
        if let Action::SetTitle(t) = a {
            let t = t.title.to_text_lossy();
            self.titles.borrow_mut().push(t.clone());
            *self.title.borrow_mut() = Some(t);
        }
        true
    }
}
impl RtSurface for Rt {
    fn close(&self, _p: bool) {}
    fn cgroup(&self) -> Option<String> {
        None
    }
    fn get_title(&self) -> Option<ghostty_os::osbytes::EncodedOs> {
        None
    }
    fn get_content_scale(&self) -> ContentScale {
        ContentScale { x: 1.0, y: 1.0 }
    }
    fn get_size(&self) -> SurfaceSize {
        SurfaceSize {
            width: 800,
            height: 600,
        }
    }
    fn get_cursor_pos(&self) -> CursorPos {
        CursorPos { x: 0.0, y: 0.0 }
    }
    fn clipboard_request(&self, _c: Clipboard, _s: ClipboardRequest) -> bool {
        false
    }
    fn set_clipboard(&self, _c: Clipboard, _x: &[(String, Vec<u8>)], _f: bool) {}
    fn default_termio_env(&self) -> Vec<(std::ffi::OsString, std::ffi::OsString)> {
        vec![]
    }
    fn gl_proc_address(&self, name: &str) -> *const std::ffi::c_void {
        self.gl.proc_address(name)
    }
    fn external_io(&self) -> Option<Arc<dyn ExternalIo>> {
        Some(self.sink.clone())
    }
}

struct Harness {
    app: App,
    rt: Rc<Rt>,
    surface: Rc<Surface>,
    _gl: Rc<Headless>,
}

fn harness() -> Option<Harness> {
    harness_with(&[])
}

fn harness_with(extra: &[&str]) -> Option<Harness> {
    let gl = match Headless::new() {
        Ok(g) => Rc::new(g),
        Err(e) => {
            eprintln!("SKIP: headless EGL unavailable: {e}");
            return None;
        }
    };
    gl.set_viewport(800, 600);
    let rt = Rc::new(Rt {
        gl: gl.clone(),
        sink: Arc::default(),
        title: RefCell::default(),
        titles: RefCell::default(),
    });
    let mut config = Config::new_default();
    let args: Vec<String> = ["--config-default-files=false", "--cursor-style-blink=false"]
        .iter()
        .chain(extra)
        .map(|a| (*a).to_owned())
        .collect();
    config
        .load_iter(&mut ghostty_config::cli_args::VecIterator::new(args))
        .unwrap();
    config.finalize().unwrap();
    let app = App::new(Arc::new(NopWaker)).unwrap();
    let surface = app
        .create_surface(1, config, rt.clone(), rt.clone())
        .unwrap();
    Some(Harness {
        app,
        rt,
        surface,
        _gl: gl,
    })
}

impl Harness {
    /// Tick until `cond` holds (the IO thread writes on its own time).
    fn until(&self, what: &str, cond: impl Fn(&Self) -> bool) {
        let start = Instant::now();
        while !cond(self) {
            assert!(start.elapsed() < Duration::from_secs(10), "timeout: {what}");
            self.app.tick(self.rt.as_ref()).unwrap();
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    fn written(&self) -> Vec<(WriteOrigin, Vec<u8>)> {
        self.rt.sink.0.lock().unwrap().clone()
    }
}

#[test]
fn text_is_in_the_terminal_when_feed_returns() {
    let Some(h) = harness() else { return };
    h.surface.feed(b"hello \x1b[31mworld\x1b[0m");
    assert!(h.surface.lock_terminal().plain_string().unwrap().contains("hello world"));
}

/// More surface messages in one feed than the app mailbox holds: the feed
/// returns at once, a second feed while they wait queues behind them, and the
/// ticks deliver them in order. Spilled title changes in a row are one (the
/// last: here "after" takes the place of "title 299"), so none comes twice or
/// out of order, and the last always arrives.
#[test]
fn one_feed_with_many_titles_does_not_wait_on_itself() {
    let Some(h) = harness() else { return };
    let mut bytes = Vec::new();
    for n in 0..300 {
        bytes.extend(format!("\x1b]2;title {n}\x07").bytes());
    }
    within(5, "a feed of 300 titles", || h.surface.feed(&bytes));
    within(5, "a feed behind the spill", || h.surface.feed(b"\x1b]2;after\x07"));
    h.until("the title after", |h| h.rt.title.borrow().as_deref() == Some("after"));
    let titles = h.rt.titles.borrow().clone();
    let (last, numbered) = titles.split_last().unwrap();
    assert_eq!(last, "after");
    let n: Vec<usize> = numbered.iter().map(|t| t.strip_prefix("title ").unwrap().parse().unwrap()).collect();
    assert!(n.windows(2).all(|w| w[0] < w[1]), "in order, none twice: {n:?}");
    assert_eq!(&n[..10], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9], "what fit went as it was");
    assert!(n.len() < 100, "the spill is bounded by coalescing: {} titles", n.len());

    // The last of a spilled run always arrives.
    let more: String = (0..300).map(|n| format!("\x1b]2;b {n}\x07")).collect();
    within(5, "another feed of 300 titles", || h.surface.feed(more.as_bytes()));
    h.until("the last title", |h| h.rt.title.borrow().as_deref() == Some("b 299"));
}

/// More answers in one feed than the IO mailbox holds, and nobody ticks: the
/// IO thread makes room and sends the rest itself.
#[test]
fn answers_beyond_the_io_mailbox_arrive_without_a_tick() {
    let Some(h) = harness() else { return };
    let asks = "\x1b[5n".repeat(400);
    within(5, "a feed of 400 questions", || h.surface.feed(asks.as_bytes()));
    let start = Instant::now();
    while h.written().first().map_or(0, |(_, d)| d.len()) < 400 * 4 {
        assert!(start.elapsed() < Duration::from_secs(10), "answers stalled: {:?}", h.written().first().map(|(_, d)| d.len()));
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(h.written(), vec![(WriteOrigin::Reply, b"\x1b[0n".repeat(400))]);
}

/// A key pressed while the feed's messages still wait comes after them: here
/// after the switch to linefeed mode, so Enter is CR LF.
#[test]
fn input_does_not_overtake_what_a_feed_left_queued() {
    let Some(h) = harness() else { return };
    let mut asks = "\x1b[5n".repeat(200).into_bytes();
    asks.extend(b"\x1b[20h");
    within(5, "the feed", || h.surface.feed(&asks));
    let enter = KeyEvent { action: KeyAction::Press, key: Key::Enter, ..KeyEvent::default() };
    h.surface.key_callback(enter).unwrap();
    h.until("enter", |h| h.written().last().is_some_and(|(o, _)| *o == WriteOrigin::Input));
    assert_eq!(
        h.written(),
        vec![(WriteOrigin::Reply, b"\x1b[0n".repeat(200)), (WriteOrigin::Input, b"\r\n".to_vec())]
    );
}

/// The title report is the terminal's answer, not the person's input.
#[test]
fn a_title_report_is_an_answer() {
    let Some(h) = harness_with(&["--title-report=true"]) else { return };
    h.surface.feed(b"\x1b[21t");
    h.until("the report", |h| !h.written().is_empty());
    assert_eq!(h.written(), vec![(WriteOrigin::Reply, b"\x1b]l\x1b\\".to_vec())]);
}

/// A fence comes after everything asked before it.
#[test]
fn a_fence_follows_what_was_asked_before_it() {
    let Some(h) = harness() else { return };
    h.surface.feed(b"\x1b[5n");
    h.surface.fence(7);
    h.until("the fence", |h| !h.rt.sink.1.lock().unwrap().is_empty());
    assert_eq!(*h.rt.sink.1.lock().unwrap(), vec![7, 4], "the fence after the four bytes of the answer");
}

/// The terminal's answers and the person's keys reach the sink apart, and the
/// answers in the order they were asked.
#[test]
fn answers_and_keys_are_told_apart() {
    let Some(h) = harness() else { return };
    h.surface.feed(b"\x1b[6n\x1b[?996n\x1b[c");
    h.until("three answers", |h| {
        h.written().first().is_some_and(|(_, d)| d.ends_with(b"c"))
    });
    assert_eq!(
        h.written(),
        // Light: no color scheme callback yet, so the conditional state's default.
        vec![(WriteOrigin::Reply, b"\x1b[1;1R\x1b[?997;2n\x1b[?62;22;52c".to_vec())]
    );

    h.rt.sink.0.lock().unwrap().clear();
    let key = KeyEvent {
        action: KeyAction::Press,
        key: Key::KeyA,
        mods: Mods::default(),
        utf8: b"a",
        unshifted_codepoint: 'a' as u32,
        ..KeyEvent::default()
    };
    h.surface.key_callback(key).unwrap();
    h.until("the key", |h| !h.written().is_empty());
    assert_eq!(h.written(), vec![(WriteOrigin::Input, b"a".to_vec())]);
}

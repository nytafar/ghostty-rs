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
struct Sink(Mutex<Vec<(WriteOrigin, Vec<u8>)>>);
impl ExternalIo for Sink {
    fn write(&self, data: &[u8], origin: WriteOrigin) {
        let mut all = self.0.lock().unwrap();
        // Adjacent writes of the same origin read as one.
        match all.last_mut() {
            Some((o, d)) if *o == origin => d.extend_from_slice(data),
            _ => all.push((origin, data.to_vec())),
        }
    }
}

struct Rt {
    gl: Rc<Headless>,
    sink: Arc<Sink>,
    title: RefCell<Option<String>>,
}
impl RtApp for Rt {
    fn perform_action(&self, _t: Target<SurfaceId>, a: Action) -> bool {
        if let Action::SetTitle(t) = a {
            *self.title.borrow_mut() = Some(t.title.to_text_lossy());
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
    });
    let mut config = Config::new_default();
    let args: Vec<String> = ["--config-default-files=false", "--cursor-style-blink=false"]
        .map(String::from)
        .to_vec();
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
/// returns, and the next ticks deliver the rest in order.
#[test]
fn one_feed_with_many_titles_does_not_wait_on_itself() {
    let Some(h) = harness() else { return };
    let mut bytes = Vec::new();
    for n in 0..300 {
        bytes.extend(format!("\x1b]2;title {n}\x07").bytes());
    }
    let start = Instant::now();
    h.surface.feed(&bytes);
    assert!(start.elapsed() < Duration::from_secs(2), "feed waited");
    h.until("the last title", |h| {
        h.rt.title.borrow().as_deref() == Some("title 299")
    });
    // And a feed after the spill queues behind it, not before.
    h.surface.feed(b"\x1b]2;after\x07");
    h.until("the title after", |h| h.rt.title.borrow().as_deref() == Some("after"));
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

//! Graft in a browser: the same app on wasm32 + WebGPU, started from the demo repository
//! (`demo::web`) and answered by the in-memory worker (`web_git.rs`). rune.recipes serves it at
//! /graft/: full window, laid out at the window's size (never under `MIN_SIZE`, drawn smaller when
//! the window is), and in place of its still on the home page (`?embed`), laid out at the app's
//! own `SIZE` and drawn scaled to fit, as the still shows it. The System appearance follows the
//! page's, copying goes to the page's clipboard, and what needs the machine says why it can't.

use std::cell::{Cell, RefCell};

use rune::{AppHandle, Cx, El, Waker};
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;

use crate::demo::Demo;
use crate::state::AppState;
use crate::{MIN_SIZE, SIZE};

thread_local! {
    static HANDLE: RefCell<Option<AppHandle<AppState>>> = const { RefCell::new(None) };
    static EMBEDDED: Cell<bool> = const { Cell::new(false) };
    /// The model the first frame is drawn from, until the worker takes it over.
    static DEMO: RefCell<Option<Demo>> = const { RefCell::new(None) };
}

/// The page's entry: mounts on its `<canvas id="app">`, sized by the page's CSS.
#[wasm_bindgen(start)]
pub fn start() {
    let window = web_sys::window();
    let embedded = window
        .as_ref()
        .and_then(|w| w.location().search().ok())
        .is_some_and(|q| q.contains("embed"));
    EMBEDDED.set(embedded);
    let spec = rune::AppSpec::<AppState> {
        min_size: Some(MIN_SIZE),
        // The window's own faces, built in as natively: Inter's variable weights (Graft sets
        // 380 to 600) and IBM Plex Mono, so the page draws what the still shows.
        fonts: rune_theme_opencode::FONTS,
        families: rune_theme_opencode::FAMILIES,
        setup: Some(setup),
        poll: Some(crate::poll),
        on_key: Some(crate::on_key),
        ..rune::AppSpec::new("Graft", SIZE, init, view)
    };
    let app = rune::App::new(spec).canvas_id("app");
    HANDLE.with(|h| *h.borrow_mut() = Some(app.handle()));
    if let Err(error) = app.try_run() {
        web_sys::console::error_1(&error.into());
    }
}

fn init() -> AppState {
    let mut s = AppState::new_empty();
    let demo = crate::demo::web(&mut s, prefers_dark());
    DEMO.with(|slot| *slot.borrow_mut() = Some(demo));
    s
}

/// From here on the demo repository answers the app's Git commands, as the worker thread and
/// `git` do natively.
fn setup(s: &mut AppState, waker: Waker) {
    s.fixture_mode = false;
    s.bootstrapped = true;
    if let Some(demo) = DEMO.with(|slot| slot.borrow_mut().take()) {
        crate::web_git::adopt(demo);
    }
    crate::worker::start_worker(s, waker);
    follow_appearance();
}

/// Graft's view, zoomed so it lays out in the window it was made for: its own `SIZE` in place of
/// the still, else the page's size but never under `MIN_SIZE`.
fn view(s: &AppState, cx: &mut Cx<AppState>) -> El {
    // Read so the view runs again when the window resizes; the size itself is the canvas's, in CSS
    // pixels, the window's points before any zoom.
    let _ = cx.window_size();
    if let Some((w, h)) = canvas_size() {
        let zoom = if EMBEDDED.get() {
            (w / SIZE.0).min(h / SIZE.1)
        } else {
            (w / MIN_SIZE.0).min(h / MIN_SIZE.1).min(1.0)
        };
        cx.zoom(zoom);
    }
    crate::view(s, cx)
}

fn canvas_size() -> Option<(f32, f32)> {
    let canvas = web_sys::window()?.document()?.get_element_by_id("app")?;
    let (w, h) = (canvas.client_width(), canvas.client_height());
    (w > 0 && h > 0).then_some((w as f32, h as f32))
}

fn dark_query() -> Option<web_sys::MediaQueryList> {
    web_sys::window()?
        .match_media("(prefers-color-scheme: dark)")
        .ok()?
}

fn prefers_dark() -> bool {
    dark_query().is_some_and(|query| query.matches())
}

/// Graft's System appearance is the page's, and switches with it.
fn follow_appearance() {
    let Some(query) = dark_query() else { return };
    let changed = Closure::<dyn Fn(web_sys::MediaQueryListEvent)>::new(
        |event: web_sys::MediaQueryListEvent| {
            let dark = event.matches();
            update(move |s| s.system_dark = dark);
        },
    );
    _ = query.add_event_listener_with_callback("change", changed.as_ref().unchecked_ref());
    // It listens for as long as the page shows the app.
    changed.forget();
}

fn update(change: impl FnOnce(&mut AppState) + Send + 'static) {
    HANDLE.with(|h| {
        if let Some(handle) = h.borrow().as_ref() {
            handle.update(move |s, tx| {
                change(s);
                tx.animated();
            });
        }
    });
}

/// A toast, as the native app says it couldn't do something.
fn say(message: &'static str) {
    update(move |s| s.push_toast(message, true));
}

/// Copy and Copy SHA: the page's clipboard. A frame the page didn't allow it says so.
pub fn copy_to_clipboard(text: &str) {
    let Some(window) = web_sys::window() else {
        return;
    };
    let written = window.navigator().clipboard().write_text(text);
    wasm_bindgen_futures::spawn_local(async move {
        if wasm_bindgen_futures::JsFuture::from(written).await.is_err() {
            say("The browser didn't let the page copy that.");
        }
    });
}

/// View on GitHub, Create Pull Request and the like. The demo's repositories, commits and pull
/// requests are made up, so there is no page to open.
pub fn open_external_url(_url: &str) {
    say("The live demo stays in this page: its commits and pull requests aren't on GitHub.");
}

/// Shortcuts read as the visitor's keyboard writes them: ⌘ on Apple's, Ctrl elsewhere.
pub fn apple() -> bool {
    let Some(navigator) = web_sys::window().map(|w| w.navigator()) else {
        return false;
    };
    let platform = navigator.platform().unwrap_or_default();
    ["Mac", "iPhone", "iPad"]
        .iter()
        .any(|name| platform.contains(name))
}

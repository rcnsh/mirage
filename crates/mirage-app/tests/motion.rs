//! The app's motion on the runtime a real window gets. Rune lands a commit no input caused (an
//! engine result, a chat stream) at once unless it asks for motion, and `Runtime::new` in
//! `ui.rs` animates every commit, so these build the app itself and deliver changes the way
//! `AppHandle` does, with `Runtime::update`.

use mirage_app::app::build;
use mirage_app::scenes::SCENES;
use mirage_app::state::State;
use rune::{ElementInfo, Env, Runtime};

const DT: f64 = 1.0 / 60.0;

/// The app on `scene`, settled.
fn app(scene: &str) -> Runtime<State> {
    let mut rt = build(None).headless_runtime((1280.0, 800.0), Env::new(false, 1.0));
    rt.frame(0.0);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == scene).expect("scene");
    rt.update(|s, _| seed(s));
    rt.frame(DT);
    rt.settle_all();
    rt.frame(DT);
    rt
}

fn el(rt: &Runtime<State>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("{key} isn't drawn"))
}

#[test]
fn a_notice_from_background_work_fades_in_and_the_screen_glides_down() {
    let mut rt = app("chat-empty");
    let top = el(&rt, "screen").rect[1];
    rt.update(|s, tx| s.show_notice(tx, "scenarios: something broke"));
    rt.frame(DT);
    let (screen, notice) = (el(&rt, "screen"), el(&rt, "notice"));
    assert!(screen.target[1] > top + 20.0, "the notice takes a row: {screen:?}");
    assert!(screen.rect[1] < screen.target[1] - 20.0, "the screen glides down rather than jumping: {:?} → {:?}", screen.rect, screen.target);
    assert!(notice.opacity < 0.5, "the notice fades in: {}", notice.opacity);
    rt.settle_all();
    rt.frame(DT);
    let screen = el(&rt, "screen");
    assert_eq!(screen.rect, screen.target, "and lands");
}

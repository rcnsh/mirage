//! What the test files share: a scene on a runtime, what it drew and the keys pressed on it.

use mirage_app::app::view;
use mirage_app::scenes::SCENES;
use mirage_app::state::State;
use rune::{ElementInfo, Env, Key, KeyEvent, Mods, Runtime};

pub const DT: f64 = 1.0 / 60.0;

pub fn scene_with(name: &str, size: (f32, f32), edit: impl FnOnce(&mut State)) -> Runtime<State> {
    scene_in(name, false, size, edit)
}

/// `edit` runs before the first frame: a change made after that, outside an event, doesn't draw.
pub fn scene_in(name: &str, dark: bool, size: (f32, f32), edit: impl FnOnce(&mut State)) -> Runtime<State> {
    let mut s = State::new(None);
    let (_, seed) = SCENES.iter().find(|(n, _)| *n == name).expect("scene");
    seed(&mut s);
    edit(&mut s);
    let mut rt = Runtime::new(s, view, size, Env::new(dark, 1.0));
    rt.frame(0.0);
    rt.frame(DT);
    rt
}

pub fn frames(rt: &mut Runtime<State>, n: usize) {
    for _ in 0..n {
        rt.frame(DT);
    }
}

pub fn press(rt: &mut Runtime<State>, key: Key) {
    press_with(rt, key, Mods::default());
}

pub fn press_with(rt: &mut Runtime<State>, key: Key, mods: Mods) {
    rt.key(KeyEvent { key: key.clone(), mods });
    rt.key_up(KeyEvent { key, mods });
    frames(rt, 3);
}

/// The element keyed `key` (its own key, not its path).
pub fn element(rt: &Runtime<State>, key: &str) -> ElementInfo {
    rt.elements().into_iter().find(|e| e.key.as_deref() == Some(key) && !e.exiting).unwrap_or_else(|| panic!("{key} isn't drawn"))
}

pub fn focused(rt: &Runtime<State>) -> Option<ElementInfo> {
    rt.elements().into_iter().find(|e| e.focused)
}

pub fn texts_in(rt: &Runtime<State>, key: &str) -> Vec<String> {
    let [x, y, w, h] = element(rt, key).rect;
    rt.elements().into_iter().filter(|e| e.rect[0] >= x - 0.5 && e.rect[1] >= y - 0.5 && e.rect[0] + e.rect[2] <= x + w + 0.5 && e.rect[1] + e.rect[3] <= y + h + 0.5).filter_map(|e| e.text).collect()
}

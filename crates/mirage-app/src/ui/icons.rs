//! The app's icons: one set on a 16 grid, one 1.35 stroke with round caps, each drawn in its
//! element's colour.

use rune::Icon;

macro_rules! icons {
    ($($name:ident $id:literal $d:literal)*) => {
        $(pub static $name: Icon = Icon {
            name: concat!("mirage-", $id),
            view: 16.0,
            body: concat!(r#"<path d=""#, $d, r#"" fill="none" stroke="currentColor" stroke-width="1.35" stroke-linecap="round" stroke-linejoin="round"/>"#),
        };)*
    };
}

icons! {
    CHAT "chat" "M2.5 4.5a2 2 0 0 1 2-2h7a2 2 0 0 1 2 2v4a2 2 0 0 1-2 2H7l-3 3v-3a1.6 1.6 0 0 1-1.5-1.7z"
    CONNECTIONS "connections" "M6 2v3M10 2v3M4 5h8v2.5a4 4 0 0 1-8 0zM8 11.5V14"
    ENVIRONMENTS "environments" "M8 2.2 14 5.4 8 8.6 2 5.4zM2.6 8.4 8 11.2l5.4-2.8M2.6 11.2 8 14l5.4-2.8"
    RUNS "runs" "M2.5 13.5h11M4.5 11V8M8 11V3M11.5 11V6"
    SETTINGS "settings" "M2.5 5h5M11 5h2.5M2.5 11H5M8.5 11h5M9.2 3.3a1.7 1.7 0 1 0 0 3.4 1.7 1.7 0 0 0 0-3.4zM6.8 9.3a1.7 1.7 0 1 0 0 3.4 1.7 1.7 0 0 0 0-3.4z"
    ABOUT "about" "M8 2.2a5.8 5.8 0 1 0 0 11.6A5.8 5.8 0 0 0 8 2.2zM8 7.4V11M8 5v.1"
    SEARCH "search" "M7 2.8a4.2 4.2 0 1 0 0 8.4 4.2 4.2 0 0 0 0-8.4zM10.2 10.2l3.3 3.3"
    SIDEBAR "sidebar" "M4 2.8h8a1.7 1.7 0 0 1 1.7 1.7v7a1.7 1.7 0 0 1-1.7 1.7H4a1.7 1.7 0 0 1-1.7-1.7v-7A1.7 1.7 0 0 1 4 2.8zM6.3 2.8v10.4"
    PAUSE "pause" "M5.5 3.5v9M10.5 3.5v9"
    PLAY "play" "M5 3.2v9.6L12.5 8z"
    RIGHT "right" "M6 3.5 10.5 8 6 12.5"
    DOWN "down" "M3.5 6 8 10.5 12.5 6"
    LEFT "left" "M10 3.5 5.5 8l4.5 4.5"
    UP "up" "M3.5 10 8 5.5 12.5 10"
    ARROW_UP "arrow-up" "M8 13V3.5M4 7.2 8 3.2l4 4"
    ARROW_DOWN "arrow-down" "M8 3v9.5M4 8.8l4 4 4-4"
    PLUS "plus" "M8 3v10M3 8h10"
    CLOSE "close" "M4 4l8 8M12 4l-8 8"
    COPY "copy" "M6 5.5h6a1 1 0 0 1 1 1v6a1 1 0 0 1-1 1H6a1 1 0 0 1-1-1v-6a1 1 0 0 1 1-1zM3 10.5v-7a1 1 0 0 1 1-1h6.5"
    CHECK "check" "M3 8.5 6.5 12 13 4.5"
    MORE "more" "M3.2 7.45a.55.55 0 1 0 0 1.1.55.55 0 0 0 0-1.1zM8 7.45a.55.55 0 1 0 0 1.1.55.55 0 0 0 0-1.1zM12.8 7.45a.55.55 0 1 0 0 1.1.55.55 0 0 0 0-1.1z"
    FORK "fork" "M4.5 2.5v3c0 2 3.5 2 3.5 4.5v3.5M11.5 2.5v3C11.5 7.5 8 7.5 8 10"
    REDO "redo" "M13 8a5 5 0 1 1-1.6-3.7M13 2.5v3h-3"
    EDIT "edit" "M3 13l.6-2.8 7-7 2.2 2.2-7 7z"
    EXTERNAL "external" "M6.5 3.5H4a1 1 0 0 0-1 1V12a1 1 0 0 0 1 1h7.5a1 1 0 0 0 1-1V9.5M9.5 2.8h3.7v3.7M13 3 7.5 8.5"
    ALERT "alert" "M8 2.5 14 13H2zM8 6.5v3M8 11.2v.1"
    TRASH "trash" "M3 4.5h10M6 4.5v-2h4v2M4.5 4.5l.5 9h6l.5-9"
    RECORD "record" "M8 2.5a5.5 5.5 0 1 0 0 11 5.5 5.5 0 0 0 0-11zM8 6.2a1.8 1.8 0 1 0 0 3.6 1.8 1.8 0 0 0 0-3.6z"
    GLOBE "globe" "M8 2.3a5.7 5.7 0 1 0 0 11.4A5.7 5.7 0 0 0 8 2.3zM2.5 8h11M8 2.3c-4 3.5-4 8 0 11.4 4-3.5 4-8 0-11.4z"
    RETURN "return" "M13 3.5v4a2 2 0 0 1-2 2H3.5M6 7 3.5 9.5 6 12"
    THEME "theme" "M8 2.3a5.7 5.7 0 1 0 0 11.4zM8 2.3a5.7 5.7 0 0 1 0 11.4"
    GATEWAY "gateway" "M2.5 13.5v-8L8 2.5l5.5 3v8M6 13.5V9h4v4.5"
}

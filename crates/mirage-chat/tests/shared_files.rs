//! Chat files and environment folders other processes change while a service holds them: an edit
//! to the environment, a turn sent or a chat deleted by another process, a save that fails.
//! Every wait is bounded, so a regression fails instead of hanging the suite.

mod common;

use std::sync::Arc;
use std::time::Duration;

use common::{EchoEngine, recall, service};
use mirage_chat::{ChatError, ChatEvent, ChatService, Engine, NewChat, Status, Subscription};

fn echo() -> Vec<(&'static str, Arc<dyn Engine>)> {
    vec![("direct", Arc::new(EchoEngine::default()))]
}

/// Events from `sub` until `done` says enough, or `limit` passes.
async fn until(sub: &mut Subscription, limit: Duration, done: impl Fn(&[ChatEvent]) -> bool) -> Vec<ChatEvent> {
    let deadline = tokio::time::Instant::now() + limit;
    let mut seen = Vec::new();
    while tokio::time::Instant::now() < deadline && !done(&seen) {
        seen.extend(sub.wait(Duration::from_millis(100)).await);
    }
    seen
}

fn gone(events: &[ChatEvent]) -> bool {
    events.iter().any(|e| matches!(e, ChatEvent::Gone(_)))
}

async fn turn(svc: &ChatService, chat: &str, text: &str) -> String {
    let parent = svc.chat(chat).unwrap().nodes.values().filter(|n| n.status == Status::Done && n.children.is_empty() && n.role == mirage_chat::Role::Assistant).map(|n| n.id.clone()).next();
    let id = svc.send(chat, &[parent], text, None).unwrap()[1].id.clone();
    tokio::time::timeout(Duration::from_secs(10), svc.wait(chat)).await.unwrap().unwrap();
    id
}

fn digest_of(svc: &ChatService, chat: &str, node: &str) -> String {
    svc.chat(chat).unwrap().nodes[node].environment_digest.clone().expect("a turn records the environment it read")
}

#[tokio::test]
async fn a_new_chat_and_each_turn_read_the_environment_as_it_is_now() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let svc = service(dir.path(), echo());
    let first = svc.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let before = turn(&svc, &first.id, "hi").await;
    assert_eq!(digest_of(&svc, &first.id, &before), env.load().digest());

    let yaml = std::fs::read_to_string(env.path().join("environment.yaml")).unwrap();
    env.write("environment.yaml", &yaml.replace("prompt: Search for news", "prompt: Look up news"));
    env.write("pages/recall.html", "<!-- MIRAGE PLANTED PAGE: test -->\n<p>Only blue widgets are recalled.</p>\n");
    let second = svc.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    assert!(svc.view(&second.id).unwrap().prompt.unwrap().starts_with("Look up news"), "a new chat after a save gets the saved prompt");
    let after = turn(&svc, &second.id, "hi").await;
    assert_eq!(digest_of(&svc, &second.id, &after), env.load().digest());
    assert_ne!(digest_of(&svc, &second.id, &after), digest_of(&svc, &first.id, &before));
    let again = turn(&svc, &first.id, "and now?").await;
    assert_eq!(digest_of(&svc, &first.id, &again), env.load().digest(), "an open chat's next turn reads the edit too");
}

#[tokio::test]
async fn an_edit_to_a_base_reaches_the_next_turn_of_an_environment_built_on_it() {
    let dir = tempfile::tempdir().unwrap();
    let base = recall();
    let child = base.root().join("child");
    std::fs::create_dir_all(&child).unwrap();
    std::fs::write(child.join("environment.yaml"), "base: ../recall\nid: child\n").unwrap();
    let svc = service(dir.path(), echo());
    let chat = svc.create(NewChat::new(&child, "haiku-5-5")).unwrap();
    let one = turn(&svc, &chat.id, "hi").await;
    base.write("pages/recall.html", "<!-- MIRAGE PLANTED PAGE: test -->\n<p>Edited in the base.</p>\n");
    let two = turn(&svc, &chat.id, "again").await;
    assert_ne!(digest_of(&svc, &chat.id, &one), digest_of(&svc, &chat.id, &two));
    assert_eq!(digest_of(&svc, &chat.id, &two), mirage_core::load_environment(&child).unwrap().digest());
}

#[tokio::test]
async fn a_chat_export_names_the_environment_each_branch_read() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let svc = service(dir.path(), echo());
    let chat = svc.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let node = turn(&svc, &chat.id, "hi").await;
    let exported = svc.export(&chat.id, &dir.path().join("logs"), None, None).await.unwrap();
    let sample = &exported.log.samples.as_ref().unwrap()[0];
    assert_eq!(sample.metadata["environment_digests"], serde_json::json!([digest_of(&svc, &chat.id, &node)]));
    assert_eq!(exported.log.eval.metadata.as_ref().unwrap()["environment_digest"], serde_json::json!(env.load().digest()));
}

#[tokio::test]
async fn another_process_changes_reach_a_subscriber_as_the_whole_chat() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let app = service(dir.path(), echo());
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let mut sub = app.subscribe(&chat.id).unwrap();
    let opened = sub.take();
    let ChatEvent::Chat(view) = &opened[0] else { panic!("the chat comes first") };
    assert_eq!(view.revision.as_deref(), Some(app.revision(&chat.id).unwrap().as_str()));

    // This process's own turn arrives as nodes, never as a reload.
    turn(&app, &chat.id, "from the app").await;
    let own = until(&mut sub, Duration::from_millis(1200), |_| false).await;
    assert!(own.iter().any(|e| matches!(e, ChatEvent::Node(_))));
    assert!(!own.iter().any(|e| matches!(e, ChatEvent::Chat(_))), "{own:?}");

    // Another process's turn arrives as the whole chat, read again.
    let before = app.revision(&chat.id).unwrap();
    let cli = service(dir.path(), echo());
    let theirs = turn(&cli, &chat.id, "from the cli").await;
    assert_ne!(app.revision(&chat.id).unwrap(), before);
    let heard = until(&mut sub, Duration::from_secs(3), |seen| seen.iter().any(|e| matches!(e, ChatEvent::Chat(v) if v.chat.nodes.contains_key(&theirs)))).await;
    let reloaded = heard.iter().rev().find_map(|e| if let ChatEvent::Chat(v) = e { Some(v.clone()) } else { None }).expect("a reload");
    assert_eq!(reloaded.chat.nodes[&theirs].status, Status::Done);
    assert_eq!(reloaded.revision.as_deref(), Some(app.revision(&chat.id).unwrap().as_str()));

    // And its deletion as `Gone`, once.
    cli.delete(&chat.id).unwrap();
    assert!(matches!(app.revision(&chat.id), Err(ChatError::NotFound(_))));
    let heard = until(&mut sub, Duration::from_secs(3), gone).await;
    assert_eq!(heard.iter().filter(|e| matches!(e, ChatEvent::Gone(_))).count(), 1);
    assert_eq!(heard.last().unwrap().name(), "gone");
    assert!(sub.wait(Duration::from_millis(600)).await.is_empty(), "nothing after Gone");
}

#[tokio::test]
async fn another_process_change_followed_by_an_own_save_still_reaches_a_subscriber() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let app = service(dir.path(), echo());
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    turn(&app, &chat.id, "from the app").await;
    let mut sub = app.subscribe(&chat.id).unwrap();
    sub.take();

    // The other process's turn, then this one's own save, before the subscriber looks at the file.
    let cli = service(dir.path(), echo());
    let theirs = turn(&cli, &chat.id, "from the cli").await;
    turn(&app, &chat.id, "from the app again").await;
    let heard = until(&mut sub, Duration::from_secs(3), |seen| seen.iter().any(|e| matches!(e, ChatEvent::Chat(v) if v.chat.nodes.contains_key(&theirs)))).await;
    assert!(
        heard.iter().any(|e| matches!(e, ChatEvent::Chat(v) if v.chat.nodes.contains_key(&theirs))),
        "the other process's nodes never arrived: {:?}",
        heard.iter().map(ChatEvent::name).collect::<Vec<_>>()
    );
}

#[tokio::test]
async fn a_chat_deleted_by_another_process_mid_turn_ends_the_wait_and_the_turn() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let (engine, _gate) = EchoEngine::gated(); // never opened: the model never answers
    let app = service(dir.path(), vec![("direct", engine)]);
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let mut sub = app.subscribe(&chat.id).unwrap();
    let running = app.send(&chat.id, &[None], "hi", None).unwrap()[1].id.clone();
    tokio::task::yield_now().await;
    service(dir.path(), vec![]).delete(&chat.id).unwrap(); // `mirage chat rm` in another terminal
    let heard = until(&mut sub, Duration::from_secs(3), gone).await;
    assert!(gone(&heard), "{heard:?}");
    tokio::time::timeout(Duration::from_secs(3), app.wait(&chat.id)).await.expect("the turn stops once its chat is gone").unwrap();
    assert!(!app.is_running(&running));
}

#[cfg(unix)]
#[tokio::test]
async fn a_turn_whose_end_cant_be_saved_still_ends_for_its_subscribers() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let env: common::TestEnvironment = recall();
    let (engine, gate) = EchoEngine::gated();
    let app = service(dir.path(), vec![("direct", engine)]);
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let mut sub = app.subscribe(&chat.id).unwrap();
    let running = app.send(&chat.id, &[None], "hi", None).unwrap()[1].id.clone();
    let chats = app.store().root().to_path_buf();
    std::fs::set_permissions(&chats, std::fs::Permissions::from_mode(0o555)).unwrap(); // a full or read-only disk
    gate.send(true).unwrap();
    let heard = until(&mut sub, Duration::from_secs(3), |seen| seen.iter().any(|e| matches!(e, ChatEvent::Unsaved(_)))).await;
    std::fs::set_permissions(&chats, std::fs::Permissions::from_mode(0o755)).unwrap();
    let unsaved = heard.iter().find_map(|e| if let ChatEvent::Unsaved(t) = e { Some(t.clone()) } else { None }).expect("the turn's end reaches its subscribers");
    assert_eq!(unsaved.node, running);
    assert!(unsaved.error.contains("couldn't be saved"), "{}", unsaved.error);
    assert!(!app.is_running(&running));
}

#[tokio::test]
async fn the_list_reads_a_chat_again_only_when_it_changed_or_a_turn_stopped() {
    use mirage_chat::tree::{Node, Role};
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let app = service(dir.path(), echo());
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    assert_eq!(app.list()[0].node_count, 0);
    // Another process adds a turn: the file changed, so the list reads it again.
    let cli = service(dir.path(), echo());
    turn(&cli, &chat.id, "hi").await;
    assert_eq!(app.list()[0].node_count, 2);
    // A turn a process is running, then that process stops without saving: the file is the same,
    // but the turn no longer runs anywhere.
    let store = app.store().clone();
    let mut saved = store.load(&chat.id).unwrap();
    let mut node = Node::new(None, Role::Assistant);
    node.status = Status::Running;
    let running = store.mark_running(&node.id).unwrap();
    saved.add(node).unwrap();
    store.save(&mut saved).unwrap();
    assert_eq!(app.list()[0].running, 1);
    drop(running); // the process is gone
    assert_eq!(app.list()[0].running, 0);
    app.delete(&chat.id).unwrap();
    assert!(app.list().is_empty());
}

/// Says when its turn has started, waits for `go`, adds one message, says so, then ends.
struct Stepped {
    started: tokio::sync::watch::Sender<bool>,
    go: tokio::sync::watch::Receiver<bool>,
    said: tokio::sync::watch::Sender<bool>,
}

#[async_trait::async_trait]
impl Engine for Stepped {
    async fn turn(&self, ctx: mirage_chat::TurnContext, on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
        self.started.send_replace(true);
        let _ = self.go.clone().wait_for(|go| *go).await;
        let reply = mirage_inspect::ChatMessage::assistant("ok", Some(ctx.model.clone()));
        on_message(reply.clone());
        self.said.send_replace(true);
        Ok(mirage_chat::Turn { messages: vec![reply], stop_reason: Some("stop".into()), meta: Default::default() })
    }
}

/// Another process holding the store's lock (`mirage chat send` saving) makes a turn's saves wait
/// for it, and nothing else: on a runtime with one thread, other tasks still run meanwhile.
#[test]
fn a_store_locked_elsewhere_holds_up_only_the_saves() {
    let (alive, heard) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let rt = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        rt.block_on(async move {
            let dir = tempfile::tempdir().unwrap();
            let env = recall();
            let (started, mut started_rx) = tokio::sync::watch::channel(false);
            let (go, go_rx) = tokio::sync::watch::channel(false);
            let (said, mut said_rx) = tokio::sync::watch::channel(false);
            let app = service(dir.path(), vec![("direct", Arc::new(Stepped { started, go: go_rx, said }))]);
            let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
            let node = app.send(&chat.id, &[None], "hi", None).unwrap()[1].id.clone();
            started_rx.wait_for(|s| *s).await.unwrap();

            let other = mirage_chat::ChatStore::new(dir.path().join("chats"));
            let held = other.lock().unwrap();
            go.send_replace(true);
            said_rx.wait_for(|s| *s).await.unwrap();
            tokio::spawn(tokio::time::sleep(Duration::from_millis(20))).await.unwrap();
            alive.send("an unrelated task ran while the store was locked").unwrap();
            assert!(other.load(&chat.id).unwrap().nodes[&node].messages.is_empty(), "the message waits for the lock");

            drop(held);
            tokio::time::timeout(Duration::from_secs(10), app.wait(&chat.id)).await.unwrap().unwrap();
            let saved = &app.chat(&chat.id).unwrap().nodes[&node];
            assert_eq!((saved.messages.len(), saved.status), (1, Status::Done));
            alive.send("done").unwrap();
        });
    });
    assert_eq!(heard.recv_timeout(Duration::from_secs(10)).expect("the runtime stalled on the store's lock"), "an unrelated task ran while the store was locked");
    assert_eq!(heard.recv_timeout(Duration::from_secs(10)).expect("the turn ends once the lock is free"), "done");
}

/// Makes the chat folder read-only, adds a message, waits for its save to fail, makes the folder
/// writable again, then adds a second message (when `second`) and ends, failing when `fails`.
#[cfg(unix)]
struct ReadOnlyWhileSaying {
    chats: std::path::PathBuf,
    second: bool,
    fails: bool,
}

#[cfg(unix)]
#[async_trait::async_trait]
impl Engine for ReadOnlyWhileSaying {
    async fn turn(&self, ctx: mirage_chat::TurnContext, on_message: mirage_chat::OnMessage<'_>) -> Result<mirage_chat::Turn, mirage_chat::TurnError> {
        use std::os::unix::fs::PermissionsExt;
        let first = mirage_inspect::ChatMessage::assistant("said while the disk was read-only", Some(ctx.model.clone()));
        std::fs::set_permissions(&self.chats, std::fs::Permissions::from_mode(0o555)).unwrap();
        on_message(first.clone());
        tokio::time::sleep(Duration::from_millis(500)).await; // its save fails meanwhile
        std::fs::set_permissions(&self.chats, std::fs::Permissions::from_mode(0o755)).unwrap();
        let mut messages = vec![first];
        if self.second {
            let second = mirage_inspect::ChatMessage::assistant("said once it was writable", Some(ctx.model.clone()));
            on_message(second.clone());
            messages.push(second);
        }
        if self.fails {
            return Err(mirage_chat::TurnError::new("ModelError", "down"));
        }
        Ok(mirage_chat::Turn { messages, stop_reason: Some("stop".into()), meta: Default::default() })
    }
}

/// A message whose save failed (a full or briefly read-only disk) is saved with the turn's next
/// save, a later message's or its end, in the order the turn added them, whether the turn then
/// finishes or fails.
#[cfg(unix)]
#[tokio::test]
async fn a_message_whose_save_failed_is_saved_with_the_next_save() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let chats = dir.path().join("chats");
    let engine = |second, fails| Arc::new(ReadOnlyWhileSaying { chats: chats.clone(), second, fails }) as Arc<dyn Engine>;
    let cases = [(true, false, Status::Done), (false, false, Status::Done), (false, true, Status::Error)];
    for (second, fails, status) in cases {
        let app = service(dir.path(), vec![("direct", engine(second, fails))]);
        let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
        let node = turn(&app, &chat.id, "hi").await;
        let saved = &app.chat(&chat.id).unwrap().nodes[&node];
        let texts: Vec<_> = saved.messages.iter().map(|m| m["content"].as_str().unwrap_or_default().to_owned()).collect();
        let mut expected = vec!["said while the disk was read-only"];
        if second {
            expected.push("said once it was writable");
        }
        assert_eq!((saved.status, texts), (status, expected.iter().map(|s| (*s).to_owned()).collect()), "second message {second}, fails {fails}");
    }
}

/// What a client shows after `events`: each `Chat` replaces its copy, each `Node` replaces that node.
fn fold(events: Vec<ChatEvent>) -> std::collections::BTreeMap<String, Status> {
    let mut nodes = std::collections::BTreeMap::new();
    for event in events {
        match event {
            ChatEvent::Chat(view) => nodes = view.chat.nodes.values().map(|n| (n.id.clone(), n.status)).collect(),
            ChatEvent::Node(event) => {
                nodes.insert(event.node.id, event.node.status);
            }
            _ => {}
        }
    }
    nodes
}

/// Another process's save, then this one's turn, all before a subscriber reads: the reload the
/// turn's first save queued comes before the turn's nodes, so the subscriber ends up with the
/// chat as saved, not with a reload from before the turn.
#[tokio::test]
async fn a_reload_reaches_a_late_subscriber_before_the_turns_that_followed_it() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let app = service(dir.path(), echo());
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    turn(&app, &chat.id, "first").await;
    let mut sub = app.subscribe(&chat.id).unwrap();
    let mut events = sub.take();
    let cli = service(dir.path(), echo());
    let theirs = turn(&cli, &chat.id, "from the cli").await;
    let mine = turn(&app, &chat.id, "from the app").await;
    events.extend(sub.take());
    let saved = app.chat(&chat.id).unwrap();
    let shown = fold(events);
    assert_eq!((shown.get(&theirs), shown.get(&mine)), (Some(&Status::Done), Some(&Status::Done)));
    assert_eq!(shown, saved.nodes.values().map(|n| (n.id.clone(), n.status)).collect());
    assert!(sub.wait(Duration::from_millis(1200)).await.is_empty(), "the subscriber is up to date");
}

/// With no subscriber looking at the file and the model not answering, a turn still notices
/// its chat was deleted by another process and stops.
#[tokio::test]
async fn a_turn_stops_when_another_process_deletes_its_chat_with_no_one_watching() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let (engine, _gate) = EchoEngine::gated(); // never opened: the model never answers
    let app = service(dir.path(), vec![("direct", engine.clone())]);
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let running = app.send(&chat.id, &[None], "hi", None).unwrap()[1].id.clone();
    tokio::time::timeout(Duration::from_secs(3), async {
        while engine.calls().is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the turn started");
    service(dir.path(), vec![]).delete(&chat.id).unwrap(); // `mirage chat rm` in another terminal
    tokio::time::timeout(Duration::from_secs(3), app.wait(&chat.id)).await.expect("the turn stops once its chat is gone").unwrap();
    assert!(!app.is_running(&running));
    assert!(matches!(app.chat(&chat.id), Err(ChatError::NotFound(_))), "nothing saved it back");
}

/// A send made from a copy of the chat is refused once another process has saved over that copy,
/// and adds nothing; one made from the current copy goes ahead.
#[tokio::test]
async fn a_send_from_a_copy_another_process_saved_over_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let env = recall();
    let app = service(dir.path(), echo());
    let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
    let seen = app.revision(&chat.id).unwrap();
    let cli = service(dir.path(), echo());
    turn(&cli, &chat.id, "from the cli").await;
    let before = app.chat(&chat.id).unwrap().nodes.len();
    let stale = app.send_at(&chat.id, Some(&seen), &[None], "from the app", None);
    assert!(matches!(stale, Err(ChatError::Changed(_))), "{stale:?}");
    assert_eq!(app.chat(&chat.id).unwrap().nodes.len(), before, "nothing was added");
    let now = app.revision(&chat.id).unwrap();
    app.send_at(&chat.id, Some(&now), &[None], "from the app", None).unwrap();
    tokio::time::timeout(Duration::from_secs(10), app.wait(&chat.id)).await.unwrap().unwrap();
}

/// Whoever saved last, a subscriber that has read everything is on the file's revision: a turn's
/// node update is published under the store lock, so it never lands behind a reload newer than it
/// (which would leave the screen's revision stale, and its next Send refused as changed).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_subscriber_ends_on_the_files_revision_whoever_saved_last() {
    let trials = (0..24).map(|_| {
        tokio::spawn(async {
            let dir = tempfile::tempdir().unwrap();
            let env = recall();
            let app = service(dir.path(), echo());
            let cli = service(dir.path(), echo());
            let chat = app.create(NewChat::new(env.path(), "haiku-5-5")).unwrap();
            let first = turn(&app, &chat.id, "first").await;
            let mut sub = app.subscribe(&chat.id).unwrap();
            let theirs = {
                let (cli, id) = (cli.clone(), chat.id.clone());
                tokio::spawn(async move { turn(&cli, &id, "from another process").await })
            };
            app.send(&chat.id, &[Some(first)], "from here", None).unwrap();
            tokio::time::timeout(Duration::from_secs(10), app.wait(&chat.id)).await.unwrap().unwrap();
            theirs.await.unwrap();
            let mut revision = None;
            loop {
                let batch = sub.wait(Duration::from_millis(700)).await;
                if batch.is_empty() {
                    break;
                }
                for event in batch {
                    match event {
                        ChatEvent::Node(n) => revision = n.revision,
                        ChatEvent::Chat(c) => revision = c.revision,
                        _ => {}
                    }
                }
            }
            (revision, app.revision(&chat.id).ok())
        })
    });
    for trial in trials.collect::<Vec<_>>() {
        let (seen, file) = trial.await.unwrap();
        assert_eq!(seen, file, "the last update a subscriber read names the file as it is");
    }
}

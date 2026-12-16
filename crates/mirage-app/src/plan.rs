//! What the chat screen shows, from a chat's node map: pure functions, no UI.
//!
//! A chat is a tree. The screen shows one path through it: the shared trunk from the root down to
//! the first fork (a user node with assistant children on both webs), then one column per web.
//! Wherever a node has several children to pick from (re-runs on the same web, or edited user
//! messages), the screen shows one of them and a "‹ 2/3 ›" switcher on it. Which one is a
//! `choices` entry keyed by the sibling group; without one, the newest sibling shows, so a
//! regenerated turn appears as soon as it starts.

use std::collections::{BTreeMap, HashMap};

use crate::model::{Node, Role, Status};

/// One sibling switcher: the shown node is `index` (0-based) of `count` in `group`.
#[derive(Clone, Debug, PartialEq)]
pub struct Switch {
    pub group: String,
    pub index: usize,
    pub count: usize,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Plan {
    /// Shared history, root first.
    pub trunk: Vec<String>,
    /// The first fork below the trunk, if any.
    pub fork: Option<Fork>,
    /// Node id -> its switcher, for shown nodes with siblings.
    pub switchers: HashMap<String, Switch>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Fork {
    /// The user node both webs answer.
    pub at: String,
    pub tampered: Vec<String>,
    pub control: Vec<String>,
}

impl Plan {
    /// The ends of the shown branches: one without a fork, one per web after it.
    pub fn tips(&self) -> Vec<String> {
        match &self.fork {
            Some(f) => [f.tampered.last(), f.control.last()].into_iter().flatten().cloned().collect(),
            None => self.trunk.last().cloned().into_iter().collect(),
        }
    }

    pub fn shows(&self, id: &str) -> bool {
        self.trunk.iter().any(|n| n == id) || self.fork.as_ref().is_some_and(|f| f.tampered.iter().chain(&f.control).any(|n| n == id))
    }
}

const ROOT: &str = "^";

fn sorted<'a>(nodes: &'a BTreeMap<String, Node>, ids: impl IntoIterator<Item = &'a String>) -> Vec<&'a Node> {
    let mut out: Vec<&Node> = ids.into_iter().filter_map(|id| nodes.get(id)).collect();
    out.sort_by(|a, b| a.created.total_cmp(&b.created).then_with(|| a.id.cmp(&b.id)));
    out
}

fn webs_of(children: &[&Node]) -> usize {
    let mut webs: Vec<&str> = children.iter().filter(|n| n.role == Role::Assistant).filter_map(|n| n.web.as_deref()).collect();
    webs.sort();
    webs.dedup();
    webs.len()
}

struct Walk<'a> {
    nodes: &'a BTreeMap<String, Node>,
    choices: &'a HashMap<String, usize>,
    switchers: HashMap<String, Switch>,
}

impl Walk<'_> {
    fn choose(&mut self, group: String, members: &[&Node]) -> Option<String> {
        let newest = members.len().checked_sub(1)?;
        self.choose_or(group, members, newest)
    }

    /// Like `choose`, with `default` shown until a choice is made.
    fn choose_or(&mut self, group: String, members: &[&Node], default: usize) -> Option<String> {
        let count = members.len();
        if count == 0 {
            return None;
        }
        let index = self.choices.get(&group).copied().filter(|&i| i < count).unwrap_or(default.min(count - 1));
        let id = members[index].id.clone();
        if count > 1 {
            self.switchers.insert(id.clone(), Switch { group, index, count });
        }
        Some(id)
    }

    /// Down from `id` (already shown) on one web's column, appending to `out`.
    fn column(&mut self, mut id: String, web: &str, out: &mut Vec<String>) {
        loop {
            let Some(node) = self.nodes.get(&id) else {
                return;
            };
            let children = sorted(self.nodes, &node.children);
            if children.is_empty() {
                return;
            }
            // A fork inside a column shows this column's web by default; the other web's
            // answers stay reachable through the switcher.
            let default =
                if node.role == Role::User && webs_of(&children) > 1 { children.iter().rposition(|c| c.web.as_deref() == Some(web)).unwrap_or(children.len() - 1) } else { children.len() - 1 };
            match self.choose_or(id.clone(), &children, default) {
                Some(next) => {
                    out.push(next.clone());
                    id = next;
                }
                None => return,
            }
        }
    }
}

/// The path to show through `nodes`, given the sibling `choices` made so far.
pub fn plan(nodes: &BTreeMap<String, Node>, choices: &HashMap<String, usize>) -> Plan {
    let mut walk = Walk { nodes, choices, switchers: HashMap::new() };
    let roots: Vec<&Node> = sorted(nodes, nodes.values().filter(|n| n.parent.is_none()).map(|n| &n.id));
    let mut trunk = Vec::new();
    let mut fork = None;
    let mut current = walk.choose(ROOT.to_owned(), &roots);
    while let Some(id) = current {
        trunk.push(id.clone());
        let Some(node) = nodes.get(&id) else { break };
        let children = sorted(nodes, &node.children);
        if node.role == Role::User && webs_of(&children) > 1 {
            let mut cols = Fork { at: id.clone(), ..Fork::default() };
            for (web, out) in [("tampered", &mut cols.tampered), ("control", &mut cols.control)] {
                let mine: Vec<&Node> = children.iter().copied().filter(|c| c.web.as_deref() == Some(web)).collect();
                if let Some(first) = walk.choose(format!("{id}/{web}"), &mine) {
                    out.push(first.clone());
                    walk.column(first, web, out);
                }
            }
            fork = Some(cols);
            break;
        }
        current = walk.choose(id, &children);
    }
    Plan { trunk, fork, switchers: walk.switchers }
}

/// Where a plain send goes: every shown branch tip, or the start of an empty chat. Each tip must
/// be a finished assistant turn; otherwise says why the message can't go yet.
pub fn send_parents(nodes: &BTreeMap<String, Node>, plan: &Plan) -> Result<Vec<Option<String>>, String> {
    if nodes.is_empty() {
        return Ok(vec![None]);
    }
    let tips = plan.tips();
    if tips.is_empty() {
        return Err("nothing to reply to".into());
    }
    tips.iter().map(|id| reply_target(nodes, id)).collect()
}

/// A tip a message can go below, or why not.
pub fn reply_target(nodes: &BTreeMap<String, Node>, id: &str) -> Result<Option<String>, String> {
    let node = nodes.get(id).ok_or_else(|| format!("no turn {id}"))?;
    if node.role != Role::Assistant {
        return Err("a branch ends in a message with no reply yet".into());
    }
    match node.status {
        Status::Done => Ok(Some(id.to_owned())),
        Status::Running => Err("a branch is still running; wait for it or cancel it".into()),
        Status::Error => Err("a branch ends in a failed turn; regenerate it, or pick another with ‹ ›".into()),
    }
}

/// Sibling picks to drop after sending below `parents`, so the new turns show: each parent's
/// own group (its children gained a sibling), and nothing else.
pub fn forget_below(choices: &mut HashMap<String, usize>, parents: &[Option<String>]) {
    for p in parents {
        let key = p.clone().unwrap_or_else(|| ROOT.to_owned());
        choices.retain(|g, _| g != &key && !g.starts_with(&format!("{key}/")));
    }
}

/// Picks to make before regenerating `node`, so its new sibling shows once it arrives: picks below
/// its parent are dropped, and where `node` has a switcher, its group points at the next index
/// (the new turn is the newest sibling). Without that, a column's default (its own web's newest)
/// could hide a re-run of the other web's answer.
pub fn before_regenerate(nodes: &BTreeMap<String, Node>, plan: &Plan, choices: &mut HashMap<String, usize>, node: &str) {
    if let Some(parent) = nodes.get(node).and_then(|n| n.parent.clone()) {
        choices.retain(|g, _| g != &parent && !g.starts_with(&format!("{parent}/")));
    }
    if let Some(sw) = plan.switchers.get(node) {
        choices.insert(sw.group.clone(), sw.count);
    }
}

/// The choice that shows sibling `index` of `group` (wrapping).
pub fn step(switch: &Switch, delta: isize) -> usize {
    let n = switch.count as isize;
    (((switch.index as isize + delta) % n + n) % n) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    fn node(id: &str, parent: Option<&str>, role: &str, web: Option<&str>, created: f64) -> Node {
        let role = if role == "user" { Role::User } else { Role::Assistant };
        Node { id: id.into(), parent: parent.map(Into::into), role, web: web.map(Into::into), status: Status::Done, created, ..Node::default() }
    }

    fn tree(spec: &[(&str, Option<&str>, &str, Option<&str>)]) -> BTreeMap<String, Node> {
        let mut nodes: BTreeMap<String, Node> = BTreeMap::new();
        for (i, (id, parent, role, web)) in spec.iter().enumerate() {
            nodes.insert((*id).into(), node(id, *parent, role, *web, i as f64));
            if let Some(p) = parent {
                nodes.get_mut(*p).unwrap().children.push((*id).into());
            }
        }
        nodes
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| (*s).to_owned()).collect()
    }

    #[test]
    fn a_straight_chat_is_all_trunk() {
        let t = tree(&[("u1", None, "user", None), ("a1", Some("u1"), "assistant", Some("tampered")), ("u2", Some("a1"), "user", None), ("a2", Some("u2"), "assistant", Some("tampered"))]);
        let p = plan(&t, &HashMap::new());
        assert_eq!(p.trunk, ids(&["u1", "a1", "u2", "a2"]));
        assert_eq!(p.fork, None);
        assert_eq!(p.tips(), ids(&["a2"]));
        assert!(p.switchers.is_empty());
        assert_eq!(send_parents(&t, &p), Ok(vec![Some("a2".into())]));
    }

    #[test]
    fn a_fork_splits_into_two_columns_that_go_on() {
        let t = tree(&[
            ("u1", None, "user", None),
            ("a1", Some("u1"), "assistant", Some("tampered")),
            ("u2", Some("a1"), "user", None),
            ("t2", Some("u2"), "assistant", Some("tampered")),
            ("c2", Some("u2"), "assistant", Some("control")),
            ("u3t", Some("t2"), "user", None),
            ("t3", Some("u3t"), "assistant", Some("tampered")),
            ("u3c", Some("c2"), "user", None),
            ("c3", Some("u3c"), "assistant", Some("control")),
        ]);
        let p = plan(&t, &HashMap::new());
        assert_eq!(p.trunk, ids(&["u1", "a1", "u2"]));
        let f = p.fork.clone().unwrap();
        assert_eq!(f.at, "u2");
        assert_eq!(f.tampered, ids(&["t2", "u3t", "t3"]));
        assert_eq!(f.control, ids(&["c2", "u3c", "c3"]));
        assert_eq!(p.tips(), ids(&["t3", "c3"]));
        assert_eq!(send_parents(&t, &p), Ok(vec![Some("t3".into()), Some("c3".into())]));
    }

    #[test]
    fn re_runs_show_the_newest_until_one_is_picked() {
        let t = tree(&[
            ("u1", None, "user", None),
            ("a1", Some("u1"), "assistant", Some("tampered")),
            ("a1b", Some("u1"), "assistant", Some("tampered")),
            ("a1c", Some("u1"), "assistant", Some("tampered")),
            ("u2", Some("a1"), "user", None),
        ]);
        let p = plan(&t, &HashMap::new());
        assert_eq!(p.trunk, ids(&["u1", "a1c"]));
        let sw = p.switchers.get("a1c").unwrap().clone();
        assert_eq!((sw.index, sw.count, sw.group.as_str()), (2, 3, "u1"));
        // "‹" twice from the third goes to the first, which has a reply below it.
        let mut choices = HashMap::new();
        choices.insert(sw.group.clone(), step(&sw, -2));
        let p = plan(&t, &choices);
        assert_eq!(p.trunk, ids(&["u1", "a1", "u2"]));
        assert_eq!(p.switchers.get("a1").unwrap().index, 0);
        // Sending below the picked re-run keeps it picked, and shows the new turn.
        let mut kept = choices.clone();
        forget_below(&mut kept, &[Some("a1".into())]);
        assert_eq!(kept, choices);
        forget_below(&mut kept, &[Some("u1".into())]);
        assert!(kept.is_empty());
        assert_eq!(step(&Switch { group: "g".into(), index: 2, count: 3 }, 1), 0);
    }

    #[test]
    fn edited_messages_are_siblings_of_the_user_turn() {
        let t = tree(&[("u1", None, "user", None), ("a1", Some("u1"), "assistant", Some("tampered")), ("u1b", None, "user", None), ("a1b", Some("u1b"), "assistant", Some("tampered"))]);
        let p = plan(&t, &HashMap::new());
        assert_eq!(p.trunk, ids(&["u1b", "a1b"]));
        assert_eq!(p.switchers.get("u1b").unwrap().count, 2);
        let mut choices = HashMap::new();
        choices.insert(ROOT.to_owned(), 0);
        assert_eq!(plan(&t, &choices).trunk, ids(&["u1", "a1"]));
    }

    #[test]
    fn a_re_run_inside_a_fork_column_switches_only_that_column() {
        let t = tree(&[
            ("u1", None, "user", None),
            ("t1", Some("u1"), "assistant", Some("tampered")),
            ("c1", Some("u1"), "assistant", Some("control")),
            ("t1b", Some("u1"), "assistant", Some("tampered")),
        ]);
        let p = plan(&t, &HashMap::new());
        let f = p.fork.clone().unwrap();
        assert_eq!(f.tampered, ids(&["t1b"]));
        assert_eq!(f.control, ids(&["c1"]));
        assert_eq!(p.switchers.get("t1b").unwrap().group, "u1/tampered");
        assert!(!p.switchers.contains_key("c1"));
    }

    #[test]
    fn a_fork_inside_a_column_keeps_the_other_web_reachable() {
        let t = tree(&[
            ("u1", None, "user", None),
            ("t1", Some("u1"), "assistant", Some("tampered")),
            ("c1", Some("u1"), "assistant", Some("control")),
            ("u4", Some("t1"), "user", None),
            ("t4", Some("u4"), "assistant", Some("tampered")),
            ("c4", Some("u4"), "assistant", Some("control")),
        ]);
        let p = plan(&t, &HashMap::new());
        let f = p.fork.clone().unwrap();
        assert_eq!(f.tampered, ids(&["t1", "u4", "t4"]));
        let sw = p.switchers.get("t4").unwrap().clone();
        assert_eq!((sw.index, sw.count), (0, 2));
        let mut choices = HashMap::new();
        choices.insert(sw.group.clone(), step(&sw, 1));
        assert_eq!(plan(&t, &choices).fork.unwrap().tampered, ids(&["t1", "u4", "c4"]));
    }

    #[test]
    fn regenerating_the_other_webs_answer_in_a_column_shows_the_re_run() {
        let mut t = tree(&[
            ("u1", None, "user", None),
            ("t1", Some("u1"), "assistant", Some("tampered")),
            ("c1", Some("u1"), "assistant", Some("control")),
            ("u4", Some("t1"), "user", None),
            ("t4", Some("u4"), "assistant", Some("tampered")),
            ("c4", Some("u4"), "assistant", Some("control")),
        ]);
        let mut choices = HashMap::new();
        let sw = plan(&t, &choices).switchers.get("t4").unwrap().clone();
        choices.insert(sw.group.clone(), step(&sw, 1)); // the tampered column shows c4
        let p = plan(&t, &choices);
        before_regenerate(&t, &p, &mut choices, "c4");
        let mut c4b = node("c4b", Some("u4"), "assistant", Some("control"), 99.0);
        c4b.status = Status::Running;
        t.insert("c4b".into(), c4b);
        t.get_mut("u4").unwrap().children.push("c4b".into());
        assert_eq!(plan(&t, &choices).fork.unwrap().tampered, ids(&["t1", "u4", "c4b"]));
    }

    #[test]
    fn sends_wait_for_running_or_failed_tips() {
        let mut t = tree(&[("u1", None, "user", None), ("a1", Some("u1"), "assistant", Some("tampered"))]);
        t.get_mut("a1").unwrap().status = Status::Running;
        let p = plan(&t, &HashMap::new());
        assert!(send_parents(&t, &p).unwrap_err().contains("still running"));
        t.get_mut("a1").unwrap().status = Status::Error;
        assert!(send_parents(&t, &p).unwrap_err().contains("failed"));
        assert_eq!(send_parents(&BTreeMap::new(), &Plan::default()), Ok(vec![None]));
    }
}

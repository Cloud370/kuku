//! Read-only projection of the active Session's loaded conversation windows.
use super::{Action, row};
use crate::{
    app::{Address, App},
    i18n::ui,
    text::{shorten, shorten_middle, single_line},
    theme::{MUTED, SURFACE_TEXT, emphasis, focused_row, tool_operation_color},
    transcript::{ChangeId, RecordedChange},
};
use ratatui::{
    Frame,
    layout::Rect,
    style::Style,
    text::{Line, Span},
};
use unicode_width::UnicodeWidthStr;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ChangeKey {
    address: Address,
    id: ChangeId,
}

#[derive(Default)]
pub(super) struct Changes {
    sources: Vec<(Address, [u64; 2])>,
    rows: Vec<Entry>,
    top: usize,
    cursor: usize,
}

struct Entry {
    pane: usize,
    id: ChangeId,
    tool: &'static str,
    path: String,
}

impl Entry {
    fn new(pane: usize, change: RecordedChange<'_>) -> Self {
        Self {
            pane,
            id: change.id,
            tool: change.tool,
            // Only a compact display label lives here. The transcript owns
            // the full path, arguments and preview until the user opens it.
            path: shorten_middle(&single_line(change.path), 120),
        }
    }
}

fn refresh(app: &mut App) {
    let sources = app
        .cached
        .iter()
        .filter(|address| address.session == app.active.session)
        .filter_map(|address| {
            Some((
                address,
                app.panes.get(address)?.transcript.change_revision(),
            ))
        });
    let changes = &mut app.sidebar.changes;
    let mut cached = changes.sources.iter();
    if sources.clone().all(|(address, revision)| {
        cached
            .next()
            .is_some_and(|(owner, known)| owner == address && *known == revision)
    }) && cached.next().is_none()
    {
        return;
    }
    let same_session = changes
        .sources
        .first()
        .is_some_and(|(address, _)| address.session == app.active.session);
    if !same_session {
        changes.top = 0;
        changes.cursor = 0;
    }
    let anchor = changes
        .rows
        .get(changes.cursor)
        .filter(|_| same_session && (changes.cursor > 0 || app.sidebar.overlay))
        .map(|row| row.id);
    changes.sources.clear();
    changes.rows.clear();
    for (pane, (address, revision)) in sources.enumerate() {
        changes.sources.push((address.clone(), revision));
        let transcript = &app.panes[address].transcript;
        changes.rows.extend(
            transcript
                .recorded_changes(&address.agent, None)
                .map(|change| Entry::new(pane, change)),
        );
    }
    // Recent and reading windows can overlap. A Session event is shared
    // across the two windows, but each action within it is a distinct write.
    changes
        .rows
        .sort_unstable_by_key(|row| std::cmp::Reverse(row.id));
    changes.rows.dedup_by_key(|row| row.id);
    if let Some(index) = anchor.and_then(|id| changes.rows.iter().position(|row| row.id == id)) {
        changes.top = index.saturating_sub(changes.cursor.saturating_sub(changes.top));
        changes.cursor = index;
    }
}

pub(super) fn render(frame: &mut Frame<'_>, app: &mut App, area: Rect) {
    if area.is_empty() {
        return;
    }
    refresh(app);
    let t = ui();
    let width = usize::from(area.width);
    let muted = Style::new().fg(MUTED);
    let overlay = app.sidebar.overlay;
    let changes = &mut app.sidebar.changes;
    let count = changes.rows.len();
    let limit = usize::from(area.height.saturating_sub(1)) / 2;
    changes.top = changes.top.min(count.saturating_sub(limit));
    if overlay && limit > 0 {
        changes.cursor = changes.cursor.min(count.saturating_sub(1));
        changes.top = changes
            .top
            .clamp((changes.cursor + 1).saturating_sub(limit), changes.cursor);
    } else {
        changes.cursor = changes.top;
    }
    let range = if count > limit && limit > 0 {
        format!("{}–{}/{count}", changes.top + 1, changes.top + limit)
    } else {
        count.to_string()
    };
    let scope = shorten(t.changes_loaded(), width.saturating_sub(range.width() + 1));
    frame.render_widget(
        Line::styled(format!("{scope} {range}"), muted),
        row(area, 0),
    );
    if count == 0 && area.height > 1 {
        frame.render_widget(Line::styled(t.changes_empty(), muted), row(area, 1));
    }
    for (i, entry) in changes
        .rows
        .iter()
        .skip(changes.top)
        .take(limit)
        .enumerate()
    {
        let y = i as u16 * 2 + 1;
        let hit = Rect::new(area.x, area.y + y, area.width, 2);
        let selected = overlay && changes.top + i == changes.cursor;
        if selected {
            frame.buffer_mut().set_style(hit, focused_row());
        }
        let address = &changes.sources[entry.pane].0;
        let verb = match entry.tool {
            "remove_file" => t.tool_removed(),
            "edit_file" => t.tool_edited(),
            _ => t.tool_wrote(),
        };
        let source = match entry.id.action {
            None => "",
            Some(_) if width < 25 => " JS",
            Some(_) => " · run_js",
        };
        let agent = shorten(
            &single_line(&address.agent),
            width.saturating_sub(verb.width() + source.width() + 6),
        );
        frame.render_widget(
            Line::from(vec![
                Span::styled(if selected { "› " } else { "▸ " }, muted),
                Span::styled(
                    shorten_middle(&entry.path, width.saturating_sub(2)),
                    emphasis(SURFACE_TEXT),
                ),
            ]),
            row(area, y),
        );
        frame.render_widget(
            Line::from(vec![
                Span::styled(
                    format!("  {verb}"),
                    Style::new().fg(tool_operation_color(entry.tool)),
                ),
                Span::styled(format!("{source} · @{agent}"), muted),
            ]),
            row(area, y + 1),
        );
        let key = ChangeKey {
            address: address.clone(),
            id: entry.id,
        };
        app.sidebar.hits.push((hit, Action::Change(key)));
    }
}

pub(super) fn open_selected(app: &mut App) -> bool {
    let changes = &app.sidebar.changes;
    let Some(entry) = changes.rows.get(changes.cursor) else {
        return false;
    };
    let key = ChangeKey {
        address: changes.sources[entry.pane].0.clone(),
        id: entry.id,
    };
    select(app, key);
    matches!(app.modal, Some(crate::app::Modal::Output(_)))
}

pub(super) fn select(app: &mut App, key: ChangeKey) {
    let address = &key.address;
    if address.session != app.active.session || !app.cached.contains(address) {
        return;
    }
    let Some(pane) = app.panes.get(address) else {
        return;
    };
    let view = pane
        .transcript
        .recorded_changes(&address.agent, Some(key.id.event))
        .find(|change| change.id == key.id)
        .and_then(|change| change.view(&address.agent));
    if let Some(view) = view {
        app.show_output(view);
    }
}

pub(super) fn scroll(app: &mut App, delta: isize) {
    let changes = &mut app.sidebar.changes;
    if app.sidebar.overlay {
        changes.cursor = changes
            .cursor
            .saturating_add_signed(delta)
            .min(changes.rows.len().saturating_sub(1));
    } else {
        changes.top = changes.top.saturating_add_signed(delta);
        changes.cursor = changes.top;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{app::Modal, i18n::Locale, transcript::HistoryRequest};
    use kuku_client::{HistoryEntry, HistoryPage};
    use ratatui::{Terminal, backend::TestBackend};
    use serde_json::{Value, json};

    fn app() -> App {
        let mut app = App::new("/work".into(), None);
        app.effects.clear();
        app
    }

    fn draw(app: &mut App, height: u16) -> String {
        app.sidebar.hits.clear();
        let mut terminal = Terminal::new(TestBackend::new(32, height)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render(frame, app, area);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .chunks(32)
            .map(|row| row.iter().map(|cell| cell.symbol()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn hit(app: &App, index: usize) -> ChangeKey {
        let Action::Change(key) = &app.sidebar.hits[index].1 else {
            panic!("expected change")
        };
        key.clone()
    }

    fn write(path: &str) -> Value {
        json!({"kind":"file_write","path":path,"canonical_path":format!("/work/{path}"),
            "commit_state":"committed","created":true,"line_count":1,
            "raw_text_after":"saved content","content_hash_after":"new"})
    }

    fn entry(agent: &str, id: u64, status: &str, result: Value) -> HistoryEntry {
        serde_json::from_value(json!({
            "type":"tool_result","id":id,"agent":agent,"turn":5,"turn_number":2,
            "tool_call_id":format!("call-{id}"),"status":status,
            "structured":result,"output_id":"must-not-read",
        }))
        .unwrap()
    }

    #[test]
    fn only_durable_committed_writes_are_shown_and_stale_hits_are_ignored() {
        let mut app = app();
        let transcript = &mut app.pane_mut().transcript;
        let mut incomplete = write("missing");
        incomplete.as_object_mut().unwrap().remove("commit_state");
        let mut pending = write("pending");
        pending["commit_state"] = json!("published_unconfirmed");
        for record in [
            entry("main", 1, "ok", incomplete),
            entry("main", 2, "ok", pending),
            entry("main", 3, "error", write("failed")),
            entry("peer", 4, "ok", write("wrong-owner")),
        ] {
            transcript.apply(record, None);
        }
        let revision = transcript.change_revision();
        transcript.live(
            1,
            Some(5),
            Some(2),
            &json!({"type":"tool_end",
            "id":"call-5","status":"ok","result":write("preview")}),
        );
        assert_eq!(revision, transcript.change_revision());
        assert!(draw(&mut app, 5).contains("No confirmed writes"));
        assert!(app.sidebar.hits.is_empty());
        app.pane_mut()
            .transcript
            .apply(entry("main", 5, "ok", write("real.rs")), None);
        let text = Locale::Zh.using(|| draw(&mut app, 5)).replace(' ', "");
        assert!(text.contains("已加载") && text.contains("real.rs") && text.contains("已写入"));
        let key = hit(&app, 0);
        select(&mut app, key.clone());
        let Some(Modal::Output(viewer)) = app.modal.take() else {
            panic!("missing preview")
        };
        assert!(viewer.tool.evidence.contains("@main · Turn 2 · write_file"));
        assert!(
            viewer
                .output_lines(50)
                .iter()
                .any(|line| line.to_string().contains("saved content"))
        );
        assert!(app.effects.is_empty());
        app.pane_mut().transcript.invalidate_after_rewind();
        select(&mut app, key);
        assert!(app.modal.is_none() && app.effects.is_empty());
        assert!(draw(&mut app, 5).contains("No confirmed writes"));
    }

    #[test]
    fn partial_scripts_keep_each_confirmed_host_action_in_the_right_session() {
        let mut app = app();
        app.pane_mut().draft.set_text("keep editing".into());
        let main = app.active.clone();
        let other = Address::main("other-session".into());
        app.panes
            .entry(other.clone())
            .or_default()
            .transcript
            .apply(entry("main", 20, "ok", write("not-here")), None);
        app.cached.push_back(other);
        let peer = Address::new(main.session.clone(), "peer".into());
        let action = |id: &str, tool: &str, status: &str, result: Value| {
            json!({
                "id":id,"tool":tool,"status":status,"result":result,"truncated":false,"summary":""
            })
        };
        let script = json!({
            "kind":"workspace_script_result","value":write("fake-return"),"timed_out":true,
            "cleanup_incomplete":false,"not_dispatched":1,
            "actions":[
                action("a","write_file","ok",write("repeat.rs")),
                action("b","write_file","unknown",write("unknown")),
                action("c","read_file","ok",write("wrong-kind")),
                action("d","edit_file","ok",json!({"kind":"file_edit","path":"repeat.rs",
                    "canonical_path":"/work/repeat.rs","commit_state":"committed",
                    "change":{"preview":"-old\n+new","added_lines":1,"removed_lines":1}})),
                action("e","remove_file","ok",json!({"kind":"file_remove","path":"gone.rs",
                    "canonical_path":"/work/gone.rs","commit_state":"committed","bytes_removed":20}))
            ]
        });
        app.panes
            .entry(peer.clone())
            .or_default()
            .transcript
            .apply(entry("peer", 10, "error", script), None);
        app.cached.push_back(peer);
        let text = draw(&mut app, 5);
        assert!(text.contains("Loaded history 1–2/3") && text.contains("gone.rs"));
        assert!(text.contains("run_js · @peer") && !text.contains("not-here"));
        scroll(&mut app, 1);
        assert_eq!(draw(&mut app, 5).matches("repeat.rs").count(), 2);
        let edit = hit(&app, 0);
        select(&mut app, edit);
        let Some(Modal::Output(viewer)) = app.modal.take() else {
            panic!("missing edit")
        };
        assert!(
            viewer
                .tool
                .evidence
                .contains("@peer · Turn 2 · run_js · d · edit_file")
        );
        assert!(
            viewer
                .output_lines(60)
                .iter()
                .any(|line| line.to_string().contains("new"))
        );
        assert_eq!(app.active, main);
        assert_eq!(app.pane().draft.text(), "keep editing");
        assert!(app.effects.is_empty());
    }

    #[test]
    fn overlapping_windows_deduplicate_results_and_release_unloaded_pages() {
        let mut app = app();
        let page = |id, path, next_before| HistoryPage {
            entries: vec![entry("main", id, "ok", write(path))],
            rewind_groups: Vec::new(),
            next_before,
        };
        let transcript = &mut app.pane_mut().transcript;
        transcript.replace_recent(page(10, "latest", Some(10)));
        transcript.scroll(0, 50, 6);
        transcript.apply_page(HistoryRequest::Older(10), page(5, "older", None));
        let text = draw(&mut app, 7);
        assert_eq!(text.matches("latest").count(), 1);
        assert!(text.contains("older"));
        let older = hit(&app, 1);
        app.pane_mut().transcript.show_latest();
        assert!(!draw(&mut app, 7).contains("older"));
        select(&mut app, older);
        assert!(app.modal.is_none());
    }

    #[test]
    fn peer_rewind_expires_cached_writes_and_hits_until_reselection() {
        use crate::jobs::{Job, Update};

        for operation in ["message_rewind", "history_jump"] {
            let mut app = app();
            app.update(Update::Connected {
                endpoint: "http://127.0.0.1:6789".into(),
                workspace: app.workspace.clone(),
            });
            app.complete_test_permissions();
            let main = app.active.clone();
            let peer = Address::new(main.session.clone(), "peer".into());
            app.select(peer.clone(), true, String::new());
            app.pane_mut().draft.insert("unfinished");
            app.update(Update::Observation(
                app.selection(),
                serde_json::from_value(json!({
                    "type":"committed","id":10,"agent":"peer","kind":"tool.result",
                    "entry":entry("peer", 10, "ok", write("peer.rs")),
                }))
                .unwrap(),
            ));
            app.pane_mut().transcript.scroll(0, 50, 6);
            app.select(main, true, String::new());
            app.pane_mut()
                .transcript
                .apply(entry("main", 7, "ok", write("main.rs")), None);
            app.effects.clear();
            let observe = |app: &mut App, id: u64| {
                app.update(Update::Observation(
                    app.selection(),
                    serde_json::from_value(json!({
                        "type":"committed","id":id,"agent":"peer","kind":"runtime.operation",
                        "operation":operation,"state_changed":true,
                    }))
                    .unwrap(),
                ));
            };
            // A replay older than the peer's loaded cursor must not evict it.
            observe(&mut app, 9);
            assert!(draw(&mut app, 5).contains("peer.rs"));
            let stale = hit(&app, 0);
            observe(&mut app, 11);
            // The mouse release or Enter can precede the next frame.
            select(&mut app, stale);
            assert!(app.modal.is_none() && !open_selected(&mut app));
            let text = draw(&mut app, 5);
            assert!(text.contains("main.rs") && !text.contains("peer.rs"));
            assert!(
                matches!(app.effects.as_slice(), [Job::Refresh(target)] if target == &app.selection())
            );

            app.effects.clear();
            app.select(peer, true, String::new());
            assert_eq!(app.pane().draft.text(), "unfinished");
            assert!(!app.pane().transcript.is_reading());
            assert!(
                matches!(app.effects.as_slice(), [Job::Observe(target)] if target == &app.selection())
            );
        }
    }

    #[test]
    fn keyboard_keeps_the_visible_result_when_new_changes_arrive() {
        let mut app = app();
        app.sidebar.overlay = true;
        for id in 1..=4 {
            app.pane_mut()
                .transcript
                .apply(entry("main", id, "ok", write(&format!("file-{id}"))), None);
        }
        draw(&mut app, 5);
        scroll(&mut app, 2);
        assert!(draw(&mut app, 5).contains("› file-2"));
        app.pane_mut()
            .transcript
            .apply(entry("main", 5, "ok", write("newest")), None);
        assert!(draw(&mut app, 5).contains("› file-2"));
        // Workspace key dispatch closes the overlay before opening details.
        app.sidebar.overlay = false;
        assert!(open_selected(&mut app));
        let Some(Modal::Output(viewer)) = app.modal.take() else {
            panic!("missing selection")
        };
        assert_eq!(viewer.tool.invocation, "file-2");
        assert!(app.effects.is_empty());
    }
}

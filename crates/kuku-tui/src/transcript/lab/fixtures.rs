//! Service data for the offline component catalog. No client, file or provider.
use super::catalog::Part;
use crate::{
    app::App,
    jobs::{
        Update,
        background::{Preview, Request, Response},
    },
};
use kuku::config::{ModelRef, ProviderFormat, RequestedOutput};
use kuku_client::{
    AgentSelection, HistoryEntry, HistoryKind, HistoryPage, Input, InputSource, InputTiming,
    JobPage, JobSnapshot, MemoryChange, MemoryDocument, MemoryEdit, MemoryEntry, MemoryMode,
    MemoryOrigin, MemoryScope, MemorySnapshot, MemoryStatus, MemoryUpdate, ModelCatalog,
    ModelSummary, OutputChunk, OutputSegment, OutputStream, QueuedInput, Receipt, Snapshot,
};
use serde_json::json;

const CONTEXT: u32 = 128_000;
const MODEL: &str = "deepseek-flash";
const CONNECTION: &str = "deepseek";
const TITLE: &str = "检查测试报告";
pub(super) const DRAFT: &str = "附上失败用例和复现命令。\n保留原始日志，不改阈值。";

fn selection() -> AgentSelection {
    AgentSelection {
        request_url: "https://example.invalid/v1/chat/completions".into(),
        connection: CONNECTION.into(),
        model: MODEL.into(),
        protocol: ProviderFormat::OpenAiChat,
        tools: Vec::new(),
        image_input: Default::default(),
        output: RequestedOutput::Text,
        context_window_tokens: Some(CONTEXT),
        max_output_tokens: Some(8192),
        settings: kuku::ProviderSettings {
            reasoning_effort: Some("high".into()),
            requested_reasoning_effort: Some("high".into()),
            ..Default::default()
        },
        capabilities: kuku::ProviderCapabilities {
            reasoning_efforts: ["low", "high", "max"].map(String::from).into(),
            ..Default::default()
        },
    }
}

pub(super) fn models() -> ModelCatalog {
    let routes = [
        (CONNECTION, MODEL),
        (CONNECTION, "deepseek-pro"),
        ("openai", "gpt-6.2-sol"),
        ("openai", "gpt-6.1-terra"),
        ("local", "dev-coder"),
    ];
    ModelCatalog {
        default_model: ModelRef {
            connection: "openai".into(),
            model: "gpt-6.2-sol".into(),
        },
        connections: Vec::new(),
        models: routes
            .into_iter()
            .map(|(connection, model)| ModelSummary {
                connection: connection.into(),
                model: model.into(),
                purpose: None,
                settings: None,
                output: Some(RequestedOutput::Text),
                request_url: None,
                capabilities: None,
                error: None,
            })
            .collect(),
    }
}

pub(super) fn document() -> MemoryDocument {
    let note = "测试报告附上失败用例名和复现命令。";
    MemoryDocument {
        scope: MemoryScope::Project,
        version: "example-v2".into(),
        content: format!("## 报告\n- {note}"),
        entries: vec![MemoryEntry {
            text: note.into(),
            heading: Some("报告".into()),
            origin: None,
            reference: None,
            stale: false,
        }],
    }
}

fn memory(app: &App) -> MemorySnapshot {
    let note = "报告中用毫秒表示耗时。";
    let change = MemoryChange {
        edit: MemoryEdit {
            scope: MemoryScope::Project,
            heading: Some("报告".into()),
            before: None,
            after: Some(note.into()),
            reference: None,
        },
        origin: MemoryOrigin {
            id: "message-4".into(),
            session: app.active.session.clone(),
            agent: "main".into(),
            turn: 2,
            event: 4,
            excerpt: "以后这个项目的耗时都用毫秒。".into(),
            model: MODEL.into(),
        },
    };
    MemorySnapshot {
        mode: MemoryMode::Suggest,
        supplied: vec![document()],
        updates: vec![MemoryUpdate {
            workspace: app.workspace.clone(),
            version: "example-v2".into(),
            id: "proposal-1".into(),
            status: MemoryStatus::Suggested,
            change,
            detail: None,
            turn: 2,
            model: MODEL.into(),
        }],
        ..Default::default()
    }
}

fn history(agent: &str, part: Part) -> HistoryPage {
    let (request, response) = match agent {
        "audit" => (
            "复核统计口径，检查每项耗时。",
            "**4 个用例**，共 1000 ms。失败项也计入平均耗时。",
        ),
        "tests" => (
            "保留原日志，只复现 retry 失败。",
            "已复现。阈值 500 ms，实际 600 ms。",
        ),
        _ => (
            "跑一下报告测试，看看慢在哪里。",
            "共 4 项，只有 **retry** 超时。实际 600 ms，比阈值高 100 ms。",
        ),
    };
    let (follow_up, reply) = match part {
        Part::Memory => (
            "以后这个项目的耗时都用毫秒。",
            "我提出了一条项目记忆，等你确认。",
        ),
        Part::Question => (
            "给我一份统计摘要，先确认口径。",
            "我先确认平均耗时的计算范围。",
        ),
        Part::Approval => ("另外保存一份失败记录。", "准备把失败记录写入 report.md。"),
        _ => (
            "给我一份可以放进 PR 的摘要。",
            "已把失败记录单独列出，原始日志已保留。",
        ),
    };
    let mut entries = Vec::new();
    for (turn, user, answer) in [(1, request, response), (2, follow_up, reply)] {
        for (kind, text) in [(HistoryKind::User, user), (HistoryKind::Assistant, answer)] {
            entries.push(HistoryEntry {
                id: entries.len() as u64 + 2,
                agent: agent.into(),
                turn: Some(turn),
                source: (kind == HistoryKind::User).then_some(InputSource::User),
                kind,
                text: Some(text.into()),
                turn_summary: None,
                details: [("turn_number".into(), json!(turn))].into_iter().collect(),
            });
        }
        if agent != "main" {
            break;
        }
    }
    HistoryPage {
        entries,
        rewind_groups: vec![],
        next_before: None,
    }
}

pub(super) fn load(app: &mut App, part: Part) {
    let active = &app.active.agent;
    let team = matches!(
        part,
        Part::Replay | Part::Sidebar | Part::Job | Part::Stop | Part::Roster
    );
    let roster = if team {
        json!([
            {"address":"main","status":"idle","creation_event_id":1,"pending_inputs":0,"admitted_task":TITLE},
            {"address":"audit","status":"idle","creation_event_id":7,"pending_inputs":0,"admitted_task":"复核统计口径"},
            {"address":"tests","status":"running","creation_event_id":8,"pending_inputs":0,"admitted_task":"复现失败用例","execution_id":46}
        ])
    } else {
        json!([])
    };
    let request = match part {
        Part::Question => json!([{"id":"question-1","agent":"main","turn":2,"tool_call_id":"ask-1",
            "text":"报告里的平均耗时应该覆盖哪些用例？","options":["包含全部用例","只计算通过的用例","按结果分别统计"],"if_unanswered":"wait","extended":false}]),
        _ => json!([]),
    };
    let permission = if part == Part::Approval {
        json!({"id":"permission-1","conversation":"main","turn":2,"tool_call_id":"write-1","tool":"write_file","risk":"high",
            "summary":"写入 report.md","candidate":"report.md\n+ retry    600 ms    FAIL\n+ threshold: 500 ms","source":"tool"})
    } else {
        json!(null)
    };
    let status = match part {
        Part::Question | Part::Approval => "waiting",
        Part::Queue => "running",
        _ if active == "tests" => "running",
        _ => "idle",
    };
    let creation = match active.as_str() {
        "tests" => 8,
        "audit" => 7,
        _ => 1,
    };
    let mut snapshot: Snapshot = serde_json::from_value(json!({
        "session_id":app.active.session,"workspace":app.workspace,"cursor":65,
        "pending":[],"session_costs":kuku_client::SessionCostSummary::default(),"agents":roster,
        "agent":{"address":active,"creation_event_id":creation,"status":status,
            "turn":2,"execution_id":(status!="idle").then_some(46),"pending_inputs":0,
            "config":{"connection":CONNECTION,"model":MODEL},
            "usage":{
                "model_requests":2,"unreported_requests":0,
                "input_tokens":26800,"output_tokens":1654,
                "input_reported_requests":2,"output_reported_requests":2,
                "cache_read_input_tokens":21440,"cache_measured_input_tokens":26800,
                "cache_measured_read_tokens":21440,
                "generation_output_tokens":1654,"generation_elapsed_us":12600000,
                "latest_context":{"input_tokens":13400,"input_limit_tokens":CONTEXT}
            },
            "questions":request,"permission":permission}
    }))
    .expect("component snapshot");
    snapshot.selection = Some(selection());
    if part == Part::Memory {
        snapshot.agent.memory = memory(app).into();
    }
    if part == Part::Queue {
        for (id, text, timing) in [
            (60, "把失败日志附在报告后面。", InputTiming::NextStep),
            (61, "再导出 HTML 版本。", InputTiming::NextTurn),
        ] {
            let key = format!("queue-{id}");
            let mut input = Input::new(key.clone(), "main", text);
            input.timing = timing;
            snapshot.pending.push(QueuedInput {
                input,
                receipt: Receipt {
                    command_id: key,
                    event_id: id,
                    agent: "main".into(),
                },
            });
        }
    }
    let mut page = history(active, part);
    if part == Part::Replay && !app.is_subagent() {
        page.entries.clear();
    }
    app.pane_mut().title = TITLE.to_owned();
    app.update(Update::Loaded(app.selection(), Box::new(snapshot), page));
    app.update(Update::WatchConnected(app.selection()));
}

fn log(id: &str) -> String {
    match id{
        "job-1"=>"parse     80 ms\nrender   120 ms\nretry    600 ms\nexport   200 ms\n4 cases · 1000 ms\n".into(),
        "job-2"=>"FAIL: test_retry\ntests/test_report.py:26\nAssertionError: 600 > 500\n".into(),
        _=>{
            let mut s=String::new();
            for i in 1..=54{
                use std::fmt::Write;
                writeln!(s,"[{:02}/80] tests/report_{:02}.csv   {:>3} ms   OK",i,i,48+3*i).unwrap();
            }
            s.push_str("Exporting report.html …\n");
            s
        }
    }
}

fn chunk(id: &str, text: String, complete: bool) -> OutputChunk {
    let bytes = text.len();
    OutputChunk {
        output_id: id.into(),
        offset: 0,
        next_offset: bytes as u64,
        total_bytes: bytes as u64,
        segments: vec![OutputSegment {
            stream: OutputStream::Stdout,
            offset: 0,
            bytes,
            text,
            raw_bytes: None,
        }],
        summary: Vec::new(),
        complete,
        capture_truncated: false,
        cleanup_incomplete: false,
        filtered: false,
        lossy_utf8: false,
        has_more: false,
    }
}

pub(super) fn output(id: &str) -> OutputChunk {
    chunk(id, format!("{}{}", log("job-3"), log("job-2")), true)
}

fn jobs() -> Vec<JobSnapshot> {
    [
        ("job-3","main","导出 HTML 报告","report.py","running",None),
        ("job-2","tests","复现耗时断言","test_retry.py","failed",Some(1)),
        ("job-1","audit","复核用例计数","summary.py","completed",Some(0)),
    ].into_iter().enumerate().map(|(i,(id,agent,title,path,status,code))|{
        let result=code.map(|code|json!({"status":if code==0 {"ok"}else{"error"},
            "summary":title,"structured":{"exit_code":code},"truncated":false,
            "output_persistence_failed":false,"cleanup_incomplete":false}));
        serde_json::from_value(json!({
            "id":id,"agent":agent,"turn":1,"tool_call_id":format!("call-{i}"),"tool":"run_command","status":status,
            "title":title,"summary":title,"started_at":30-i,"elapsed_ms":5700-i*1700,
            "command":{"mode":"program","program":"python3","args":[path]},
            "output_id":id,"output_bytes":log(id).len(),"finished_at":code.map(|_|42-i),"result":result
        })).expect("component job")
    }).collect()
}

pub(super) fn browser(request: Request, agent: &str) -> Option<Response> {
    match request {
        Request::List { current, .. } => Some(Response::List(JobPage {
            jobs: jobs()
                .into_iter()
                .filter(|job| !current || job.agent == agent)
                .collect(),
            next_before: None,
        })),
        Request::Preview { key, range, .. } => {
            let job = jobs().into_iter().find(|j| key.matches(j))?;
            let output = chunk(&job.id, log(&job.id), job.finished_at.is_some());
            Some(Response::Preview(Box::new(Preview {
                job,
                range,
                output: Ok(Some(output)),
                unchanged: false,
            })))
        }
    }
}

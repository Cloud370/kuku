//! Only the model and host facts are fixtures. Feed the real event reducer, never ANSI or UI rows.
use crate::i18n::{Locale, ui};
use crossterm::event::KeyCode;
use kuku_client::{HistoryEntry, JobSnapshot};
use serde_json::{Value, json};

pub(super) struct Scene {
    pub id: &'static str,
    title: fn(Locale) -> &'static str,
    pub steps: Vec<Step>,
    pub checkpoints: Vec<(&'static str, usize)>,
    pub tools: Vec<String>,
    pub actions: Vec<String>,
    turn: u64,
    calls: usize,
}

pub(super) enum Step {
    Commit {
        entry: Option<Box<HistoryEntry>>,
        job: Option<Box<JobSnapshot>>,
    },
    Live {
        turn: u64,
        event: Value,
    },
    Key(KeyCode),
}

impl Step {
    pub fn entry(&self) -> Option<&HistoryEntry> {
        match self {
            Self::Commit { entry, .. } => entry.as_deref(),
            _ => None,
        }
    }
}

impl Scene {
    fn new(id: &'static str, title: fn(Locale) -> &'static str) -> Self {
        Self {
            id,
            title,
            steps: vec![],
            checkpoints: vec![],
            tools: vec![],
            actions: vec![],
            turn: 0,
            calls: 0,
        }
    }

    pub fn title(&self) -> &'static str {
        (self.title)(ui())
    }

    fn push(&mut self, mut fields: Value) {
        let id = self.steps.len() + 1;
        fields["id"] = json!(id);
        fields["agent"] = json!("main");
        fields["turn"] = json!(self.turn);
        fields["turn_number"] = json!(self.turn);
        fields["ts"] = json!(format!(
            "2026-06-22T02:{:02}:{:02}.{:03}Z",
            14 + id / 60,
            id % 60,
            id * 79 % 1000
        ));
        let entry = serde_json::from_value(fields)
            .unwrap_or_else(|e| panic!("{} entry {id}: {e}", self.id));
        self.steps.push(Step::Commit {
            entry: Some(Box::new(entry)),
            job: None,
        });
    }

    fn live(&mut self, event: Value) {
        self.steps.push(Step::Live {
            turn: self.turn,
            event,
        });
    }

    fn key(&mut self, key: KeyCode) {
        self.steps.push(Step::Key(key));
    }

    fn mark(&mut self, part: &'static str) {
        self.checkpoints.push((part, self.steps.len()));
    }

    fn ask(&mut self, id: &str, text: &str, options: &[&str], policy: &str) {
        self.ok(
            "ask_user",
            json!({"question":text,"options":options,"if_unanswered":policy}),
            id,
        );
        self.push(json!({"type":"question","request_id":id,"text":text,
            "request":{"id":id,"agent":"main","turn":self.turn,"tool_call_id":format!("{}-{}",self.turn,self.calls),
                "text":text,"options":options,"if_unanswered":policy,"extended":false}}));
        self.key(KeyCode::F(2));
    }

    fn approval(&mut self, id: &str, tool: &str, summary: &str, candidate: &str) {
        self.push(json!({"type":"permission","request_id":id,"text":summary,
            "request":{"id":id,"conversation":"main","turn":self.turn,"tool_call_id":format!("{}-{}",self.turn,self.calls),
                "tool":tool,"risk":"high","summary":summary,"candidate":candidate,"source":"tool"}}));
        self.key(KeyCode::F(2));
    }

    // The browser reads the snapshot associated with this exact event, including
    // during a backward seek. The command, owner and retained output stay paired.
    fn job(
        &mut self,
        id: &str,
        agent: &str,
        script: &str,
        title: &str,
        status: &str,
        details: Value,
    ) {
        // Peer observations carry no main-pane history. Only attach a job to a
        // matching tool result or job_finished fact, never a neighbouring message.
        if !self.steps.last().and_then(Step::entry).is_some_and(|e| {
            e.details.get("job_id").is_some_and(|v| v == id)
                || e.details
                    .get("structured")
                    .is_some_and(|v| v["job_id"] == id)
        }) {
            self.steps.push(Step::Commit {
                entry: None,
                job: None,
            });
        }
        let frame = self.steps.len();
        let start = self
            .steps
            .iter()
            .find_map(|step| match step {
                Step::Commit { job: Some(j), .. } if j.id == id => Some(j.started_at),
                _ => None,
            })
            .unwrap_or(frame as u64);
        let done = status != "running";
        let job = serde_json::from_value(json!({
            "id":id,"agent":agent,"turn":self.turn,"tool_call_id":format!("{}-{}",self.turn,self.calls),
            "tool":"run_command","status":status,"title":title,"summary":title,
            "started_at":start,"elapsed_ms":if status=="timed_out" {60000} else if done {2495}else{1000},
            "command":{"mode":"program","program":"python3","args":[script]},
            "output_id":format!("out_{id}"),"finished_at":done.then_some(frame),
            "result":done.then(||json!({"status":if status=="completed" {"ok"}else{"error"},
                "summary":title,"structured":details,"truncated":false,"output_persistence_failed":false,
                "cleanup_incomplete":status=="interrupted"}))
        })).expect("recorded job");
        let Some(Step::Commit { job: slot, .. }) = self.steps.last_mut() else {
            unreachable!()
        };
        *slot = Some(Box::new(job));
    }

    fn user(&mut self, text: &str) {
        self.turn += 1;
        self.calls = 0;
        self.push(json!({"type":"user","text":text,"source":{"kind":"user"}}));
    }

    fn reply(&mut self, text: &str) {
        self.push(json!({"type":"assistant","text":text}));
        self.push(
            json!({"type":"turn_summary","turn_summary":{"elapsed_ms":12700,"input_tokens":13400,
            "output_tokens":827,"tool_calls":self.calls}}),
        );
    }

    fn stream_reply(&mut self, chunks: &[&str]) {
        for chunk in chunks {
            self.live(json!({"type":"text","content":chunk}));
        }
        self.reply(&chunks.concat());
    }

    fn think(&mut self, note: &str) {
        self.live(json!({"type":"thinking"}));
        self.live(json!({"type":"reasoning_preview","content":note}));
        self.push(json!({"type":"assistant","text":"","reasoning_preview":note}));
    }

    fn call(&mut self, name: &str, args: Value) {
        if !self.tools.iter().any(|tool| tool == name) {
            self.tools.push(name.into());
        }
        self.calls += 1;
        let id = format!("{}-{}", self.turn, self.calls);
        self.push(json!({"type":"tool_call","tool":name,"tool_call_id":id,"args":args}));
        self.live(json!({"type":"tool_start","id":id,"tool":name}));
    }

    fn result(&mut self, name: &str, mut outcome: Value) {
        let id = format!("{}-{}", self.turn, self.calls);
        if let Some(actions) = outcome["structured"]["actions"].as_array() {
            for tool in actions.iter().filter_map(|action| action["tool"].as_str()) {
                if !self.actions.iter().any(|name| name == tool) {
                    self.actions.push(tool.into());
                }
            }
        }
        outcome["type"] = json!("tool_result");
        outcome["tool"] = json!(name);
        outcome["tool_call_id"] = json!(id);
        self.push(outcome);
    }

    fn tool(&mut self, name: &str, args: Value, outcome: Value) {
        self.call(name, args);
        self.result(name, outcome);
    }

    fn ok(&mut self, name: &str, args: Value, summary: &str) {
        self.tool(
            name,
            args,
            json!({"status":"ok","summary":summary,"model_content":summary}),
        );
    }

    fn read(&mut self, path: &str, text: &str) {
        let n = text.lines().count();
        self.tool("read_file",json!({"path":path}),json!({"status":"ok","model_content":text,
            "structured":{"kind":"file_content","path":path,"start_line":1,"line_count":n,"total_lines":n}}));
    }

    fn script(
        &mut self,
        title: &str,
        code: &str,
        actions: Vec<Value>,
        returned: Value,
        diagnostic: Option<&str>,
    ) {
        let status = if diagnostic.is_some() { "error" } else { "ok" };
        self.tool("run_js",json!({"title":title,"code":code}),json!({
            "status":status,"summary":title,"model_content":diagnostic.map_or_else(||returned.to_string(),str::to_owned),
            "structured":{"kind":"workspace_script_result","value":returned,"actions":actions,"timed_out":false,
                "cleanup_incomplete":false,"not_dispatched":0}
        }));
    }
}

fn action(name: &str, status: &str, summary: &str, result: Value) -> Value {
    json!({"tool":name,"id":name,"status":status,"truncated":false,"summary":summary,"result":result})
}

fn command(args: Value, id: &str, log: &str) -> Value {
    let n = log.len();
    let lines = log.lines().count();
    json!({"kind":"command_result","invocation":{"mode":"program","program":"python3","args":args},
        "termination":"exited","started":true,"exit_code":1,"cwd":"/workspace/report","stdin":"null",
        "duration_ms":1432,"stdout_lines":lines,"stderr_lines":0,"stdout_bytes":n,"stderr_bytes":0,
        "timed_out":false,"cancelled":false,"output_id":id,"output_ref":{"id":id,"offset":0,"bytes":n},
        "capture_complete":true,"quota_truncated":false,"cleanup_incomplete":false,"output_filtered":false,
        "preview_truncated":false,"output_preview":log,"lossy_utf8":false,"dropped_events":0,"summary_lines":[],"reported_tests":[],"side_effects_observed":false})
}

const CSV: &str =
    "name,status,ms\nparse,passed,80\nrender,passed,120\nretry,failed,600\nexport,passed,200";
pub(super) const TEST_LOG: &str = "test_parse ... ok\ntest_render ... ok\ntest_retry ... FAIL\ntest_export ... ok\n\nFAIL: test_retry\n  File \"tests/test_report.py\", line 26\n    self.assertLessEqual(elapsed_ms, 500)\nAssertionError: 600 > 500\nRan 4 tests in 1.432s\nFAILED (failures=1)";
const BROKEN: &str = r#"const matches = await tools.search_text({
  path: "tests", pattern: "elapsed_ms", view: "lines"
});
return await tools.output_text({id: matches.output_ref?.id});"#;
const REPORT: &str = r#"const file = await tools.read_file({path: "tests.csv"});
if (file.status !== "ok") throw new Error(file.error);
const rows = file.result.raw_text.trim().split("\n").slice(1);
const failed = rows.map(row => row.split(","))
  .filter(([, state]) => state === "failed")
  .map(([name, , ms]) => ({name, ms: Number(ms)}));
return {total: rows.length, failed};"#;

fn review() -> Scene {
    let mut s = Scene::new("review", Locale::lab_review);
    s.user("跑一下报告测试。别改阈值，先确认哪个用例慢了。");
    s.think("先核对测试入口和仓库约定。");
    s.tool("use_skill",json!({"skill_name":"kuku-docs"}),json!({"status":"ok","summary":"loaded skill: kuku-docs",
        "model_content":"<!-- loaded: /workspace/.kuku/skills/kuku-docs -->\nUse the documentation bundled with this version.\nKeep user input and tool logs verbatim."}));
    s.ok(
        "find_files",
        json!({"pattern":"**/test_*.py"}),
        "tests/test_report.py",
    );
    s.read("tests/test_report.py","def test_retry(self):\n    elapsed_ms = measure_retry()\n    self.assertLessEqual(elapsed_ms, 500)");
    let args = json!(["-m", "unittest", "discover", "-s", "tests", "-v"]);
    s.tool("run_command",json!({"program":"python3","args":args,"title":"运行报告测试"}),
        json!({"status":"ok","summary":"1 failed, 3 passed","structured":command(args,"out_42",TEST_LOG),"model_content":TEST_LOG}));
    s.stream_reply(&[
        "**retry** 花了 ",
        "600 ms，",
        "超过阈值 ",
        "100 ms。",
        "其余 3 项通过。",
        "原始日志",
        "保留在 `out_42`。",
    ]);
    s.user("再看一下原始数据，给我一段可以放进 PR 的说明。");
    s.script(
        "定位耗时断言",
        BROKEN,
        vec![
            action(
                "search_text",
                "ok",
                "tests/test_report.py:26",
                json!({"matches":1}),
            ),
            action(
                "read_output",
                "error",
                "read_output: provide exactly one of id or name",
                Value::Null,
            ),
        ],
        Value::Null,
        Some("invalid argument: read_output: provide exactly one of id or name"),
    );
    s.think("搜索结果没有输出引用，直接读 CSV 复算。");
    s.script(
        "按用例汇总失败项",
        REPORT,
        vec![action(
            "read_file",
            "ok",
            "tests.csv",
            json!({"kind":"file_content",
        "path":"tests.csv","start_line":1,"line_count":5,"total_lines":5}),
        )],
        json!({"total":4,"failed":[{"name":"retry","ms":600}]}),
        None,
    );
    s.ok(
        "search_output",
        json!({"id":"out_42","text":"FAIL"}),
        "3 matches in stdout",
    );
    s.stream_reply(&[
        "## 测试结论\n\n",
        "仅 **retry** 失败。",
        "预期 ≤ 500 ms，",
        "实际 **600 ms**。\n\n",
        "| 用例 | 结果 | 耗时 |\n|:---|:---|---:|\n| parse | 通过 | 80 ms |\n",
        "| render | 通过 | 120 ms |\n",
        "| retry | 失败 | 600 ms |\n",
        "| export | 通过 | 200 ms |\n\n",
        "重跑这一项",
        "即可复现。\n\n",
        "```bash\npython3 -m unittest tests.test_report.Report.test_retry -v\n```\n\n",
        "> 尚未调整任何阈值。",
    ]);
    s
}

pub(super) fn failure_log() -> String {
    TEST_LOG
        .lines()
        .filter(|line| line.contains("FAIL"))
        .map(|line| format!("{line}\n"))
        .collect()
}

// Captured with a local provider and the real run_js executor. Keep only
// relative read facts and the display value. Playback never opens either file.
fn motion() -> Scene {
    let mut s = Scene::new("motion", Locale::lab_motion);
    s.user("比较两组 TUI 实测数据，启动、重开历史和按键回显各慢了多少？");
    let reads = [("baseline.json", 76), ("candidate.json", 75)]
        .into_iter()
        .map(|(path, bytes)| {
            action(
                "read_file",
                "ok",
                path,
                json!({
                  "kind":"file_content","path":path,"start_line":1,"line_count":1,
                  "total_lines":1,"size_bytes":bytes
                }),
            )
        })
        .collect();
    s.script(
        "比较两版 TUI 的性能中位数",
        r#"async function read(path) {
  const file = await tools.read_file({path});
  if (file.status !== "ok") throw new Error(file.error);
  return JSON.parse(file.result.raw_text);
}

const before = await read("baseline.json");
const after = await read("candidate.json");
const delta = key => (after[key] - before[key]).toFixed(2);

return [
  "首屏      +" + delta("ready") + " ms",
  "重开历史  +" + delta("resume") + " ms",
  "按键回显  +" + delta("input") + " ms",
  "内存占用  +" + delta("rss") + " MiB",
].join("\n");"#,
        reads,
        json!("首屏      +5.28 ms\n重开历史  +10.04 ms\n按键回显  +0.24 ms\n内存占用  +2.65 MiB"),
        None,
    );
    s.reply(
        "重开 2,760 行历史多花了 **10.04 ms**，首屏多花 **5.28 ms**。按键回显多了 **0.24 ms**。",
    );
    s
}

fn scripts() -> Scene {
    let mut s = Scene::new("scripts", Locale::lab_scripts);
    s.user("只使用 run_js 保存失败记录。读取快照，查找错误，再写精简报告。");
    s.script("读取并统计用例",REPORT,vec![action("read_file","ok","tests.csv",json!({"kind":"file_content","path":"tests.csv","start_line":1,"line_count":5,"total_lines":5}))],json!({"total":4,"failed":[{"name":"retry","ms":600}]}),None);
    s.script(
        "筛选测试输出并保存",
        r#"const run = await tools.run_command({
  program: "python3", args: ["-m", "unittest", "discover", "-v"]
});
const id = run.output_ref.id;
const hits = await tools.search_output({id, text: "FAIL"});
if (hits.status !== "ok") throw new Error(hits.error);
const draft = await tools.create_output({});
if (draft.status !== "ok") throw new Error(draft.error);
const dest = draft.result.id;
for await (const line of tools.output_lines({id})) {
  if (!line.text.includes("FAIL")) continue;
  const saved = await tools.append_output({id: dest, text: line.text + "\n"});
  if (saved.status !== "ok") throw new Error(saved.error);
}
const done = await tools.finish_output({id: dest});
if (!done.result?.capture_complete) throw new Error("partial output");
await tools.save_value({name: "retry-log", output_id: done.result.output_ref.id});
return (await tools.list_values({prefix: "retry-"})).result;"#,
        vec![
            action(
                "run_command",
                "ok",
                "exit 1",
                command(json!(["-m", "unittest", "discover", "-v"]), "out_42", TEST_LOG),
            ),
            action(
                "search_output",
                "ok",
                "3 matches",
                json!({"output_id":"out_42"}),
            ),
            action("create_output", "ok", "draft 1", json!({"id":"draft_1"})),
            action(
                "read_output",
                "ok",
                "stdout",
                json!({"id":"out_42","offset":0,"bytes":TEST_LOG.len()}),
            ),
            action("append_output", "ok", "3 lines", json!({"id":"draft_1"})),
            action(
                "finish_output",
                "ok",
                "out_43",
                json!({"output_ref":{"id":"out_43","bytes":failure_log().len(),"offset":0},"capture_complete":true}),
            ),
            action(
                "save_value",
                "ok",
                "retry-log",
                json!({"name":"retry-log","output_id":"out_43"}),
            ),
            action(
                "list_values",
                "ok",
                "1 item",
                json!({"items":[{"name":"retry-log"}]}),
            ),
        ],
        json!({"items":[{"name":"retry-log","output_id":"out_43"}]}),
        None,
    );
    s.script(
        "并行检查文件并生成预览",
        r##"const [files, stat, matches] = await Promise.all([
  tools.find_files({pattern: "*.csv"}),
  tools.stat_file({path: "tests.csv"}),
  tools.search_text({pattern: "retry", path: "tests.csv"})
]);
if (stat.status !== "ok") throw new Error(stat.error);
const path = "preview.md";
await tools.write_file({path, content: "# Report\n"});
await tools.edit_file({path, old_text: "Report", new_text: "报告"});
await tools.remove_file({path});
return {files: files.result, retry: matches.result};"##,
        vec![
            action(
                "find_files",
                "ok",
                "tests.csv",
                json!({"path":".","entry_count":1}),
            ),
            action("stat_file", "ok", "tests.csv", json!({"path":"tests.csv"})),
            action(
                "search_text",
                "ok",
                "retry,failed,600",
                json!({"matches":1}),
            ),
            action("write_file", "ok", "created preview.md", write_facts()),
            action("edit_file", "ok", "updated preview.md", edit_facts()),
            action("remove_file", "blocked", "permission denied", Value::Null),
        ],
        json!({"files":["tests.csv"],"retry":["retry,failed,600"]}),
        None,
    );
    s.script(
        "等待后台结果",
        "await new Promise(resolve => setTimeout(resolve, 800));\nreturn {ready: true};",
        vec![],
        json!({"ready":true}),
        None,
    );
    s.reply("已保存 `retry-log`。预览文件的删除请求被拒绝，`preview.md` 仍在工作区。");
    s
}

fn write_facts() -> Value {
    json!({"kind":"file_write","path":"preview.md","canonical_path":"/workspace/preview.md","content_hash_before":null,"content_hash_after":"after","commit_state":"committed","bytes_written":9,"created":true,"line_count":1,"raw_text_after":"# Report\n"})
}
fn edit_facts() -> Value {
    json!({"kind":"file_edit","path":"preview.md","canonical_path":"/workspace/preview.md","commit_state":"committed","bytes_written":9,"change":{"added_lines":1,"removed_lines":1,"preview":"-# Report\n+# 报告","preview_line_numbers":[1,1]}})
}

fn workspace() -> Scene {
    let mut s = Scene::new("files", Locale::lab_files);
    s.user("从项目约定开始，核对截图和数据。保留已有编辑，删除临时文件之前先问我。");
    s.ok(
        "list_skills",
        json!({}),
        "kuku-docs · test-report · release-notes",
    );
    s.ok(
        "search_skills",
        json!({"query":"report"}),
        "test-report · CSV 测试报告规范",
    );
    s.ok(
        "use_skill",
        json!({"skill_name":"test-report"}),
        "按用例列出耗时和状态",
    );
    s.ok(
        "find_files",
        json!({"path":"tests","pattern":"**/*.py"}),
        "tests/test_report.py",
    );
    s.ok(
        "search_text",
        json!({"pattern":"retry","path":"tests","view":"lines"}),
        "tests/test_report.py:26  self.assertLessEqual(elapsed_ms, 500)",
    );
    s.ok(
        "stat_file",
        json!({"path":"tests.csv"}),
        &format!("{} bytes · UTF-8", CSV.len()),
    );
    s.read("tests.csv", CSV);
    s.ok(
        "view_image",
        json!({"path":"docs/preview.png"}),
        "PNG · 1440 × 900",
    );
    s.tool("fetch_url",json!({"url":"https://example.test/report.csv"}),json!({"status":"error","summary":"请求超时","model_content":"The request exceeded its 10s deadline."}));
    s.ok("fetch_web",json!({"url":"https://example.test/report","model":"demo","connection":"local","prompt":"Extract column names."}),"name, status, duration_ms");
    s.reply("数据有 4 行。截图用 `duration_ms` 表示毫秒，原文件使用 `ms`，这次只改展示名。");
    s.user("把标题改成中文，另外补一个耗时列。");
    s.tool(
        "write_file",
        json!({"path":"preview.md","content":"# Report\n"}),
        json!({"status":"ok","structured":write_facts(),"summary":"新增 preview.md"}),
    );
    s.tool(
        "edit_file",
        json!({"path":"preview.md","old_text":"Report","new_text":"报告"}),
        json!({"status":"ok","structured":edit_facts(),"summary":"替换标题"}),
    );
    s.tool("edit_file",json!({"path":"report.py","old_text":"row.name","new_text":"(row.name, row.ms)"}),json!({"status":"blocked","summary":"版本冲突，未写入","model_content":"report.py changed since it was read"}));
    s.read(
        "report.py",
        "def present(row):\n    return row.name  # preserve Unicode",
    );
    s.tool("edit_file",json!({"path":"report.py","old_text":"return row.name","new_text":"return row.name, row.ms"}),json!({"status":"ok","summary":"保留现有注释","structured":{"kind":"file_edit","path":"report.py","canonical_path":"/workspace/report.py","commit_state":"committed","change":{"added_lines":1,"removed_lines":1,"preview":"-    return row.name  # preserve Unicode\n+    return row.name, row.ms  # preserve Unicode","preview_line_numbers":[2,2]}}}));
    s.tool(
        "remove_file",
        json!({"path":"previous-preview.md"}),
        json!({"status":"blocked","summary":"用户拒绝删除，文件保留"}),
    );
    s.reply("标题已更新，耗时列已补齐。`previous-preview.md` 和同事的注释都保留了。");
    s.user("可以删掉临时的 preview.md，输出放到 report.md。");
    s.tool("remove_file",json!({"path":"preview.md"}),json!({"status":"ok","summary":"移除预览","structured":{
        "kind":"file_remove","path":"preview.md","canonical_path":"/workspace/preview.md","commit_state":"committed","bytes_removed":9}}));
    s.tool("write_file",json!({"path":"report.md","content":"# 报告\n"}),json!({"status":"error","summary":"持久化未确认",
        "model_content":"fsync failed","structured":{"kind":"file_write","path":"report.md","canonical_path":"/workspace/report.md","commit_state":"published_unconfirmed",
            "created":true,"line_count":1,"bytes_written":9,"raw_text_after":"# 报告\n"}}));
    s.reply("临时文件已删除。`report.md` 已写入，磁盘同步失败，持久化尚未确认。先核对文件再继续。");
    s
}

fn document() -> Scene {
    let mut s = Scene::new("markdown", Locale::lab_markdown);
    s.user("整理一份 Markdown 说明。检查中英混排、引用、表格、嵌套列表和长链接。");
    s.reply(
        r#"# 测试报告 · Nightly

4 个用例中 **3 个通过**。`retry` 比基线 *慢了 100 ms*，~~已经修复~~ 仍需复核。

> 请保留失败证据。
>
> 即使第二次通过，也要注明首次失败的原因。

## 1. 本次变更

- [x] 解析 `tests.csv` 的 UTF-8 数据
- [x] 保留输入顺序
  - 时间采用毫秒，列名为 `duration_ms`
  - 空字段用 `—` 标记
- [ ] 在 Windows 与 Linux 上分别复跑

### 性能明细

| 用例 | 路径 | P50 | P95 | 结果 |
|:---|:---|---:|---:|:---:|
| 解析 | `src/io/csv.rs` | 55 ms | 80 ms | 通过 |
| 渲染 | `src/ui/report.rs` | 88 ms | 120 ms | 通过 |
| 重试 | `src/net/backoff/retry_after_disconnect.rs` | 420 ms | **600 ms** | 失败 |
| 导出 | `src/io/html.rs` | 120 ms | 200 ms | 通过 |

---

## 2. 复现

1. 在干净工作区执行测试。
2. 对照[测试文档](https://example.test/guides/testing?platform=windows&locale=zh-CN)检查原始日志。
3. 核对 10<sup>3</sup> 次采样的 P<sub>95</sub>。<br>保持阈值不变。

```bash
python3 -m unittest tests.test_report.Report.test_retry -v
```

```markdown
### 可直接粘贴的说明

**影响范围** 仅涉及 CSV 报告。原始数据未修改。
```

路径含空格与中文 `D:\统计 输出\报告\2026-06\summary.csv`。组合字符 é、全角标点，以及 👩‍💻 和 🧪。"#,
    );
    s
}

fn code() -> Scene {
    let mut s = Scene::new("code", Locale::lab_code);
    s.user("给我 Rust 和 TypeScript 的实现，连同配置、边界用例和最终差异。");
    s.reply(r#"## 先约束输入

```rust
#[derive(Debug, PartialEq)]
struct Run<'a> { name: &'a str, ms: u64 }

fn slow<'a>(runs: &'a [Run<'a>], budget: u64) -> Vec<&'a str> {
    runs.iter().filter(|r| r.ms > budget).map(|r| r.name).collect()
}

#[test]
fn equality_is_allowed() {
    let runs = [Run { name: "重试", ms: 500 }];
    assert!(slow(&runs, 500).is_empty());
}
```

```typescript
type Run = Readonly<{ name: string; ms: number }>;
export const slow = (runs: readonly Run[], budget = 500) =>
  runs.filter(({ ms }) => ms > budget).map(({ name }) => name);
```

```python
from pathlib import Path
import csv

with Path("tests.csv").open(encoding="utf-8", newline="") as source:
    slow = [r["name"] for r in csv.DictReader(source) if int(r["ms"]) > 500]
```

```toml
[report]
threshold_ms = 500
include = ["parse", "render", "重试"]
```

```yaml
report:
  columns: [name, status, duration_ms]
  describe: "保留失败记录"
```

```json
{"total": 4, "slow": [{"name": "retry", "ms": 600}]}
```

```diff
- if elapsed_ms >= limit:
+ if elapsed_ms > limit:
      failures.append(name)
```

```sql
SELECT name, max(duration_ms) AS worst FROM test_results GROUP BY name HAVING max(duration_ms) > 500;
```

```text
Windows    C:\Users\示例\Documents\项目\release notes\tests.csv
Linux      /home/dev/项目/release notes/tests.csv
```"#);
    s
}

fn export(s: &mut Scene, approval: bool) {
    s.call("run_command",json!({"program":"python3","args":["report.py"],"background":true,"title":"导出 HTML 报告"}));
    if approval {
        s.approval(
            "export",
            "run_command",
            "运行导出脚本，写入 report.html",
            "python3 report.py",
        );
        s.mark("approval");
        s.push(json!({"type":"permission_reply","request_id":"export","allow":true}));
    }
    s.result("run_command",json!({"status":"ok","structured":{"kind":"job","job_id":"job-17","title":"导出 HTML 报告","status":"running","elapsed_ms":1000,"output_id":"out_job-17"},"summary":"导出已转入后台"}));
    s.job(
        "job-17",
        "main",
        "report.py",
        "导出 HTML 报告",
        "running",
        Value::Null,
    );
}

fn walkthrough() -> Scene {
    use KeyCode::*;
    let mut s = Scene::new("flow", Locale::lab_walkthrough);
    s.user("先问我报告范围，再在后台导出，完成后给我路径。");
    s.ask(
        "scope",
        "这份报告包含哪些用例？",
        &["全部用例", "只保留失败用例"],
        "wait",
    );
    s.key(Down);
    s.mark("question");
    s.push(json!({"type":"question_reply","request_id":"scope","text":"全部用例"}));
    export(&mut s, true);
    s.key(F(5));
    s.mark("job-view");
    s.key(Enter);
    s.push(json!({"type":"job_finished","job_id":"job-17","status":"completed","elapsed_ms":2495,"summary":"report.html","command":{"termination":"exited","exit_code":0}}));
    s.job(
        "job-17",
        "main",
        "report.py",
        "导出 HTML 报告",
        "completed",
        json!({"exit_code":0,"termination":"exited"}),
    );
    s.key(Esc);
    s.reply("已生成 `report.html`，包含全部 **80** 个用例。");
    s
}

fn jobs() -> Scene {
    let mut s = Scene::new("jobs", Locale::lab_jobs);
    s.user("并行导出报告，取消旧任务。区分谁请求停止、进程退出和清理情况。");
    s.job(
        "job-16",
        "main",
        "legacy.py",
        "旧导出",
        "running",
        Value::Null,
    );
    s.key(KeyCode::F(5));
    s.key(KeyCode::Char('x'));
    s.mark("job-stop");
    s.key(KeyCode::Esc);
    s.key(KeyCode::Esc);
    export(&mut s, false);
    s.ok(
        "list_jobs",
        json!({}),
        "job-16  旧导出    job-17  生成 HTML",
    );
    s.tool("cancel_job", json!({"job_id":"job-16"}), json!({"status":"ok","summary":"已取消旧导出","structured":{"kind":"job_cancel_result","id":"job-16","status":"cancelled","result":{"status":"cancelled","stop_source":"agent","cleanup_incomplete":false}}}));
    s.job(
        "job-16",
        "main",
        "legacy.py",
        "旧导出",
        "cancelled",
        json!({"stop_source":"agent"}),
    );
    for (i, status, reason, termination, code, signal) in [
        (17, "completed", "正常退出", "exited", Some(0), None),
        (
            18,
            "failed",
            "命令自行返回非零退出码",
            "exited",
            Some(2),
            None,
        ),
        (
            19,
            "failed",
            "收到操作系统信号，来源未知",
            "exited",
            None,
            Some(9),
        ),
        (
            20,
            "cancelled",
            "用户在 Jobs 中取消，清理已确认",
            "cancelled",
            None,
            None,
        ),
        (
            21,
            "timed_out",
            "达到 60 秒期限，清理已确认",
            "timed_out",
            None,
            None,
        ),
        (
            22,
            "cancelled",
            "会话关闭，清理已确认",
            "cancelled",
            None,
            None,
        ),
        (
            23,
            "interrupted",
            "服务中断，清理未确认。先检查是否已生成文件。",
            "",
            None,
            None,
        ),
    ] {
        let mut row = json!({"type":"job_finished","job_id":format!("job-{i}"),"status":status,"summary":reason,"elapsed_ms":if i==21 {60000}else{2495}});
        if let Some(source) = match i {
            20 => Some("user"),
            21 => Some("timeout"),
            22 => Some("session_closed"),
            23 => Some("unknown"),
            _ => None,
        } {
            row["stop_source"] = json!(source);
            row["cleanup_incomplete"] = json!(i == 23);
        }
        if !termination.is_empty() {
            row["command"] = json!({"termination":termination,"exit_code":code,"signal":signal});
        }
        let details = json!({"termination":termination,"exit_code":code,"signal":signal,"stop_source":row["stop_source"]});
        s.push(row);
        s.job(
            &format!("job-{i}"),
            "main",
            "report.py",
            if i == 17 {
                "导出 HTML 报告"
            } else {
                reason
            },
            status,
            details,
        );
        if i == 17 {
            s.ok(
                "wait_job",
                json!({"job_id":"job-17"}),
                "job-17 · exit 0 · report.html",
            );
        }
    }
    s.reply("`report.html` 已生成。**job-23 的清理状态未知**，重跑前请先核对磁盘上的输出。");
    s
}

fn team() -> Scene {
    let mut s = Scene::new("agents", Locale::lab_agents);
    s.user("让两个 Agent 分别核对计数和复现失败，给我各自的结论。");
    s.ok(
        "list_models",
        json!({}),
        "deepseek-flash · gpt-6.2-sol · gpt-6.1-terra",
    );
    for (agent, task) in [
        ("audit", "核对 **4 个用例** 的计数"),
        ("tests", "重跑 `retry`，保留原日志"),
    ] {
        s.tool("delegate",json!({"name":agent,"task":task}),json!({"status":"ok","summary":task,"structured":{"agent":agent,"created":true,"request":format!("delegate:{agent}")}}));
    }
    s.ok(
        "send_message",
        json!({"to":"tests","message":"日志在 out_42，阈值保持 500 ms。"}),
        "已发送给 tests",
    );
    s.ok("list_agents", json!({}), "@main · @audit · @tests");
    s.push(json!({"type":"user","source":{"kind":"result","identity":{"agent":"audit","request":"delegate:audit","status":"completed"}},"text":"### 统计复核\n\n共 **4** 个用例，失败率 **25%**。\n\n```python\nassert 80 + 120 + 600 + 200 == 1000\n```"}));
    s.job(
        "job-18",
        "audit",
        "summary.py",
        "复核用例计数",
        "completed",
        json!({"exit_code":0}),
    );
    s.push(json!({"type":"user","source":{"kind":"agent","identity":"tests"},"text":"已保留日志。`job-19` 运行中。"}));
    s.job(
        "job-19",
        "tests",
        "test_retry.py",
        "复现耗时断言",
        "running",
        Value::Null,
    );
    s.mark("sidebar");
    s.push(json!({"type":"user","source":{"kind":"result","identity":{"agent":"tests","request":"delegate:tests","status":"failed"}},"text":"## 复现失败\n\n`test_retry` 仍然超时。\n\n> AssertionError: 600 > 500"}));
    s.job(
        "job-19",
        "tests",
        "test_retry.py",
        "复现耗时断言",
        "failed",
        json!({"exit_code":1}),
    );
    s.ok(
        "query_session",
        json!({"conversation":"tests","kind":"tool_result"}),
        "job-19 · exit 1",
    );
    s.reply("**audit** 确认计数正确，**tests** 复现了 600 ms 的失败。两份结果都已收到。");
    s
}

pub(super) fn suite_log() -> String {
    let mut log = (0..160)
        .map(|i| format!("test_{i:03}  文件校验完成  ✓\n"))
        .collect::<String>();
    log.push_str(TEST_LOG);
    log
}

fn outputs() -> Scene {
    let mut s = Scene::new("outputs", Locale::lab_outputs);
    s.user("运行完整套件。保留长输出，按字节提取失败片段，另外保存一份方便后续核查。");
    let args = json!(["-m", "unittest", "discover", "-v"]);
    let log = suite_log();
    let offset = log.len() - TEST_LOG.len();
    let mut result = command(args.clone(), "out_44", &log);
    result["output_preview"] = json!(format!(
        "{}…\n{TEST_LOG}",
        log.lines().take(8).collect::<Vec<_>>().join("\n")
    ));
    result["preview_truncated"] = json!(true);
    s.tool(
        "run_command",
        json!({"program":"python3","args":args}),
        json!({"status":"ok","summary":"exit 1","model_content":TEST_LOG,"structured":result}),
    );
    s.ok(
        "search_output",
        json!({"id":"out_44","text":"FAIL"}),
        &format!(
            "3 matches · offset {}",
            offset + TEST_LOG.find("FAIL").unwrap()
        ),
    );
    s.ok(
        "read_output",
        json!({"id":"out_44","offset":offset,"limit":512}),
        TEST_LOG,
    );
    s.ok(
        "save_value",
        json!({"output_id":"out_44","name":"suite-log"}),
        "suite-log → out_44",
    );
    s.ok(
        "list_values",
        json!({"prefix":"suite-"}),
        &format!("suite-log · {} bytes · out_44", log.len()),
    );
    s.ok(
        "read_output",
        json!({"name":"suite-log","offset":offset+TEST_LOG.len(),"limit":512}),
        "",
    );
    s.reply("找到了 3 处 `FAIL`，都属于 **同一个用例**。`suite-log` 保存了完整输出。");
    s.user("再试试从没有安装 Python 的环境调用，失败就停下。");
    s.tool("run_command",json!({"program":"python3","args":["--version"]}),json!({"status":"error","summary":"启动失败","model_content":"python3: No such file or directory (os error 2)"}));
    s.reply("没有找到 `python3`，因此没有启动新的测试进程。");
    s
}

fn decisions() -> Scene {
    let mut s = Scene::new("decisions", Locale::lab_decisions);
    s.user("以后这个项目的测试报告附上失败用例名。今天额外给我平均耗时。");
    s.ok("update_memory",json!({"scope":"project","quote":"以后这个项目的测试报告附上失败用例名。","text":"测试报告附上失败用例名。"}),"测试报告附上失败用例名。");
    s.ask(
        "q-1",
        "耗时包含失败用例吗？",
        &["包含", "只统计通过的用例"],
        "use_first",
    );
    s.read("tests.csv", CSV);
    s.push(json!({"type":"question_defaulted","request_id":"q-1","text":"包含"}));
    s.reply("按全部 4 个用例统计，平均耗时 **250 ms**。失败用例是 `retry`。");
    s.user("生成文件前确认名称，清理已有文件也要单独问我。");
    s.ask(
        "q-2",
        "输出文件叫什么？",
        &["report.md", "summary.md"],
        "wait",
    );
    s.push(json!({"type":"question_reply","request_id":"q-2","text":"summary.md"}));
    for (target, allow) in [("summary.md", true), ("old.md", false)] {
        s.approval(
            target,
            if allow { "write_file" } else { "remove_file" },
            &format!("{} {target}", if allow { "写入" } else { "删除" }),
            target,
        );
        s.push(json!({"type":"permission_reply","request_id":target,"allow":allow}));
    }
    s.reply("已确认文件名 `summary.md`。你拒绝了删除请求，`old.md` 已保留。");
    s
}

fn recovery() -> Scene {
    let mut s = Scene::new("recovery", Locale::lab_recovery);
    s.user("继续处理上一次未完成的导出。");
    s.push(json!({"type":"compaction","request_id":"c-1","status":"running"}));
    s.push(json!({"type":"compaction","request_id":"c-1","status":"completed","elapsed_ms":2750,
        "estimated_input_tokens_before":21300,"estimated_input_tokens_after":8100,"checkpointed_messages":12,
        "text":"已验证 tests.csv，保留原日志，尚未导出。"}));
    s.push(json!({"type":"retry","retry":{"source":"runtime.model_retry","phase":"waiting","attempt":2,"max_attempts":3,"will_retry":true,"delay_ms":1500}}));
    s.push(json!({"type":"error","code":"provider_error","text":"503 Service Unavailable","request_id":"sample-503"}));
    s.user("只做本地处理，30 秒内完成。");
    s.tool("run_js",json!({"title":"等待导出","code":"await new Promise(resolve => setTimeout(resolve, 35000));\nreturn 42;"}),json!({"status":"error","summary":"超过 30 秒","model_content":"Script timed out","structured":{"kind":"workspace_script_result","value":null,"actions":[],"timed_out":true,"cleanup_incomplete":false,"not_dispatched":0}}));
    s.tool("run_js",json!({"title":"并行复核导出","code":"return Promise.all([tools.read_file({path: 'tests.csv'}), tools.stat_file({path: 'report.html'}), tools.find_files({pattern:'report.*'})]);"}),
        json!({"status":"cancelled","summary":"执行中断","model_content":"The first action was cancelled. The second result is unknown.",
        "structured":{"kind":"workspace_script_result","value":null,"timed_out":false,"cleanup_incomplete":true,"not_dispatched":1,
        "actions":[action("read_file","cancelled","cancelled",Value::Null),action("stat_file","unknown","cleanup unconfirmed",Value::Null)]}}));
    s.push(json!({"type":"status","status":"cancelled","stop_source":"user"}));
    s.user("把刚才的结论留下来。");
    s.push(json!({"type":"status","status":"interrupted","stop_source":"unknown","partial_reply":"**已完成** 数据复核。导出仍在…"}));
    s.user("恢复之后，先查看文件。");
    s.ok("find_files", json!({"pattern":"report.*"}), "report.py");
    s.reply("未发现导出文件。原始数据还在，尚未重跑。");
    s
}

fn stream() -> Scene {
    let mut s = Scene::new("stream", Locale::lab_stream);
    s.user("边读边写，给出最小复现、失败样本和修复建议。");
    s.think("正在整理可以独立运行的复现。");
    s.read("tests.csv", CSV);
    let mut text = String::new();
    for chunk in [
        "## 复现",
        "步骤\n\n",
        "读取 **4 个",
        "样本**，",
        "只保留耗时超过 ",
        "`500 ms` 的用例。\n\n",
        "```py",
        "thon\n",
        "from csv import DictReader\n",
        "\nwith open('tests.csv', encoding='utf-8') as f:\n",
        "    for row in DictReader(f):\n",
        "        if int(row['ms']) > 500:\n",
        "            print(row['name'], row['ms'])\n",
        "```\n\n",
        "| Case | Elapsed |\n",
        "|:---|---:|\n",
        "| `retry` | 600 ms |\n\n",
        "> 首次失败日志在 ",
        "`out_42`。\n\n",
        "1. 将等待时间拆成连接和重试两段。\n",
        "2. 复跑时保持同一阈值，",
        "以便和基线比较。\n\n",
        "**结论**　",
        "只有 `retry` 超出预算。",
    ] {
        text.push_str(chunk);
        s.live(json!({"type":"text","content":chunk}));
    }
    s.reply(&text);
    s
}

pub(super) fn all() -> Vec<Scene> {
    vec![
        walkthrough(),
        review(),
        scripts(),
        stream(),
        workspace(),
        outputs(),
        jobs(),
        team(),
        decisions(),
        document(),
        code(),
        recovery(),
        motion(),
    ]
}

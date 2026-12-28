use std::borrow::Cow;
use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex};

use lru::LruCache;
use minijinja::{Environment, UndefinedBehavior, Value, syntax::SyntaxConfig};

use regex::Regex;

use crate::error::{Error, Result};
use crate::prompt::PromptCatalog;

#[derive(Clone)]
pub(crate) struct PromptRenderer(Arc<Environment<'static>>);

impl PromptCatalog {
    /// Render the note accompanying images returned by a tool over Chat Completions.
    #[doc(hidden)]
    pub fn render_chat_tool_image_continuation(&self) -> Result<String> {
        self.render(
            "runtime/chat-tool-image-continuation.md",
            minijinja::context! {},
        )
    }

    pub(crate) fn render(&self, name: &str, facts: Value) -> Result<String> {
        self.renderer().render(name, facts)
    }

    pub(crate) fn renderer(&self) -> PromptRenderer {
        static RENDERERS: LazyLock<Mutex<LruCache<PromptCatalog, PromptRenderer>>> =
            LazyLock::new(|| Mutex::new(LruCache::new(NonZeroUsize::new(32).unwrap())));
        let mut cache = RENDERERS.lock().unwrap();
        if let Some(renderer) = cache.get(self) {
            return renderer.clone();
        }
        let renderer = PromptRenderer::new(self.clone());
        cache.put(self.clone(), renderer.clone());
        renderer
    }
}

impl PromptRenderer {
    fn new(catalog: PromptCatalog) -> Self {
        let mut environment = Environment::new();
        environment.set_undefined_behavior(UndefinedBehavior::Strict);
        environment.set_fuel(Some(1_000_000));
        environment.set_syntax(
            SyntaxConfig::builder()
                .keep_trailing_newline(true)
                .trim_blocks(true)
                .lstrip_blocks(true)
                .build()
                .expect("default Prompt template syntax"),
        );
        environment.set_loader(move |name| {
            Ok(catalog
                .template_asset(name)
                .map(|asset| template_source(name, &asset.text)))
        });
        Self(Arc::new(environment))
    }

    pub(crate) fn render(&self, name: &str, facts: Value) -> Result<String> {
        let error = |err: minijinja::Error| Error::PromptRender(format!("{name}: {err}"));
        let template = self.0.get_template(name).map_err(error)?;
        let mut output = PromptOutput::default();
        template
            .render_captured_to(facts, &mut output)
            .map_err(error)?;
        String::from_utf8(output.0).map_err(|err| Error::PromptRender(format!("{name}: {err}")))
    }
}

#[derive(Default)]
struct PromptOutput(Vec<u8>);

impl Write for PromptOutput {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.0.len().saturating_add(bytes.len())
            > crate::session::RuntimeLimits::default().context_replay_bytes()
        {
            return Err(io::Error::other(
                "rendered Prompt exceeds the context replay byte limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn template_source(name: &str, text: &str) -> String {
    match name {
        "blocks/tool-guidance.md" => {
            let mut source = String::new();
            for line in text.split_inclusive('\n') {
                if let Some(rest) = line.strip_prefix("<!-- tools: ") {
                    let Some((names, body)) = rest.split_once(" -->") else {
                        continue;
                    };
                    let condition = names
                        .split_whitespace()
                        .map(|name| format!("{} in tools", serde_json::json!(name)))
                        .collect::<Vec<_>>()
                        .join(" and ");
                    if condition.is_empty() {
                        source.push_str(body);
                    } else {
                        source.push_str(&format!("{{% if {condition} %}}{body}{{% endif %}}"));
                    }
                } else {
                    source.push_str(line);
                }
            }
            source
        }
        "blocks/delegation.md" if !text.contains("{%") => format!(
            "{{% if \"delegate\" in tools and \"send_message\" in tools and \"list_agents\" in tools %}}{text}{{% endif %}}"
        ),
        "blocks/project-policy.md" if text.contains("{{models_rendered}}") => models_section()
            .replace_all(text, |captures: &regex::Captures<'_>| {
                format!(
                    "{{% if models is not none %}}\n{}{{% endif %}}",
                    &captures[0]
                )
            })
            .into_owned(),
        _ => text.to_owned(),
    }
}

pub(crate) fn render_runtime_date(catalog: &PromptCatalog, current_date: &str) -> Result<String> {
    catalog.renderer().render(
        "runtime/current-date.md",
        minijinja::context! { current_date },
    )
}

pub(crate) fn project_policy_has_date(text: &str, template: &str, current_date: &str) -> bool {
    if matches_project_policy_date(text, template, current_date) {
        return true;
    }
    if let Cow::Owned(template) = without_models(template) {
        return matches_project_policy_date(text, &template, current_date);
    }
    false
}

fn models_section() -> &'static Regex {
    static MODEL_TIERS_SECTION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\r?\n<kuku_models>\r?\n\{\{models_rendered\}\}\r?\n</kuku_models>\r?\n")
            .expect("model section pattern is valid")
    });
    &MODEL_TIERS_SECTION
}

fn without_models(template: &str) -> Cow<'_, str> {
    models_section().replace_all(template, "")
}

fn matches_project_policy_date(text: &str, template: &str, current_date: &str) -> bool {
    let mut pattern = String::from(r"\A");
    let mut rest = template;
    let mut date = false;
    while let Some((literal, placeholder)) = rest.split_once("{{") {
        pattern.push_str(&regex::escape(literal));
        let Some((name, tail)) = placeholder.split_once("}}") else {
            return false;
        };
        match name.trim() {
            "current_date" => {
                date = true;
                pattern.push_str(&regex::escape(current_date));
            }
            "workspace_root" | "platform" | "project_instructions_rendered" | "models_rendered" => {
                pattern.push_str("(?s:.*?)");
            }
            _ => return false,
        }
        rest = tail;
    }
    pattern.push_str(&regex::escape(rest));
    pattern.push_str(r"\z");
    date && Regex::new(&pattern).is_ok_and(|pattern| pattern.is_match(text))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render_project(template: &str, facts: Value) -> Result<String> {
        let mut catalog = crate::prompt::builtin_prompt_catalog();
        catalog.blocks.get_mut("project-policy").unwrap().text = template.to_owned();
        catalog.renderer().render("blocks/project-policy.md", facts)
    }

    #[test]
    fn chat_tool_image_continuation_uses_only_the_selected_catalog() {
        let name = "chat-tool-image-continuation";
        let mut catalog = crate::prompt::builtin_prompt_catalog();
        let original = catalog.runtime.remove(name).unwrap();
        let error = catalog.render_chat_tool_image_continuation().unwrap_err();
        assert!(
            error
                .to_string()
                .contains("runtime/chat-tool-image-continuation.md")
        );

        let mut fragment = original.clone();
        fragment.text = "{{ ['continue', 'now'] | join(' ') }}".into();
        catalog
            .runtime
            .insert("fixture-image-note".into(), fragment);
        let mut template = original;
        template.text = "{% include 'runtime/fixture-image-note.md' %}".into();
        catalog.runtime.insert(name.into(), template);
        assert_eq!(
            catalog.render_chat_tool_image_continuation().unwrap(),
            "continue now"
        );

        catalog.runtime.get_mut(name).unwrap().text = "{% if %}".into();
        assert!(matches!(
            catalog.render_chat_tool_image_continuation(),
            Err(Error::PromptRender(_))
        ));
    }

    #[test]
    fn conditional_guidance_follows_the_selected_tools_and_permission_mode() {
        let renderer = crate::prompt::builtin_prompt_catalog().renderer();
        let messaging = renderer
            .render(
                "blocks/delegation.md",
                minijinja::context! {
                    tools => vec!["send_message", "list_agents"],
                },
            )
            .unwrap();
        assert!(messaging.contains("sharing a saved value"));
        assert!(messaging.contains("list_agents"));
        assert!(!messaging.contains("delegate("));
        let delegation = renderer
            .render(
                "blocks/delegation.md",
                minijinja::context! { tools => vec!["delegate"] },
            )
            .unwrap();
        assert!(delegation.contains("delegate("));
        assert!(delegation.contains("automatically"));
        assert!(!delegation.contains("send_message"));
        assert!(!delegation.contains("list_agents"));

        let permission = |mode| {
            renderer
                .render(
                    "runtime/permission-mode.md",
                    minijinja::context! {
                        step => minijinja::context! { permission_mode => mode },
                        mode => if mode == "ask" { "Ask" } else { "Full" },
                        tools => vec!["run_js"],
                    },
                )
                .unwrap()
        };
        let ask = permission("ask");
        let full = permission("full");
        assert!(ask.contains("may wait for approval at its"));
        assert!(full.contains("Current workspace permission mode: Full."));
        assert!(!full.contains("may wait for approval at its"));
    }

    #[test]
    fn compaction_preserves_checkpoint_content_as_data() {
        let rendered = crate::prompt::builtin_prompt_catalog()
            .render(
                "runtime/compaction-context.md",
                minijinja::context! { checkpoint => "Earlier user text: {{ literal }}" },
            )
            .unwrap();
        assert!(rendered.contains("<kuku_checkpoint>"));
        assert!(rendered.contains("Earlier user text: {{ literal }}"));
    }

    #[test]
    fn catalog_overrides_can_include_other_registered_templates() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("blocks")).unwrap();
        std::fs::write(
            dir.path().join("system.md"),
            "{% include \"blocks/extra.md\" %}",
        )
        .unwrap();
        std::fs::write(
            dir.path().join("blocks/extra.md"),
            "{% if enabled %}{{ text }}{% endif %}",
        )
        .unwrap();
        let renderer = PromptCatalog::load_from_dir(dir.path()).unwrap().renderer();
        let render = |enabled| {
            renderer
                .render(
                    "system.md",
                    minijinja::context! {
                        enabled,
                        text => "{{ literal }}",
                    },
                )
                .unwrap()
        };
        assert_eq!(render(true), "{{ literal }}");
        assert_eq!(render(false), "");
    }

    #[test]
    fn renders_project_context_placeholders_without_interpreting_values() {
        let rendered = render_project(
            "Workspace: {{ workspace_root }}\nPlatform: {{ platform }}",
            minijinja::context! {
                workspace_root => "/code/{{untrusted}}",
                platform => "linux",
            },
        )
        .unwrap();
        assert_eq!(rendered, "Workspace: /code/{{untrusted}}\nPlatform: linux");
    }

    #[test]
    fn reports_unknown_template_variables() {
        let error = render_project("{{missing_key}}", minijinja::context! {}).unwrap_err();
        assert!(error.to_string().contains("missing_key"));
        assert!(error.to_string().contains("blocks/project-policy.md"));
    }

    #[test]
    fn renders_current_date_from_the_runtime_asset() {
        let rendered =
            render_runtime_date(&crate::prompt::builtin_prompt_catalog(), "2026-05-18").unwrap();
        assert!(rendered.contains("Current date: 2026-05-18"));
        assert!(rendered.starts_with("<kuku_runtime_date>"));
    }

    #[test]
    fn rejects_unknown_runtime_date_placeholders() {
        let mut catalog = crate::prompt::builtin_prompt_catalog();
        catalog.runtime.get_mut("current-date").unwrap().text = "{{timezone}}".into();

        let error = render_runtime_date(&catalog, "2026-05-18").unwrap_err();

        assert!(error.to_string().contains("timezone"));
    }

    #[test]
    fn project_date_matches_policy_with_models_removed() {
        let template = "Project policy\r\n- Date: {{current_date}}\r\n\r\n<kuku_models>\r\n{{models_rendered}}\r\n</kuku_models>\r\nEnd of policy";
        let without_models = render_project(
            template,
            minijinja::context! { current_date => "2026-05-19", models => Option::<Vec<String>>::None },
        ).unwrap();
        assert_eq!(
            without_models,
            "Project policy\r\n- Date: 2026-05-19\r\nEnd of policy"
        );
        let with_models = render_project(
            template,
            minijinja::context! { current_date => "2026-05-19", models => vec!["connection=work model=fixture"], models_rendered => "connection=work model=fixture" },
        ).unwrap();
        assert!(
            with_models
                .contains("<kuku_models>\r\nconnection=work model=fixture\r\n</kuku_models>")
        );
        for text in [without_models, with_models] {
            assert!(project_policy_has_date(&text, template, "2026-05-19"));
            assert!(!project_policy_has_date(&text, template, "2026-05-20"));
        }
    }

    #[test]
    fn project_date_matches_the_rendered_template_not_incidental_dates() {
        let template =
            "Project policy\n- Date: {{current_date}}\n{{project_instructions_rendered}}";
        assert!(project_policy_has_date(
            "Project policy\n- Date: 2026-05-19\nfirst note\nsecond note",
            template,
            "2026-05-19"
        ));
        for text in [
            "Project policy\n- Date: 2026-05-18\nnotes dated 2026-05-19",
            "memory recorded on 2026-05-19",
            "Project policy\n- Date: 2026-05-19",
            "- Date: 2026-05-19",
            "",
        ] {
            assert!(!project_policy_has_date(text, template, "2026-05-19"));
        }
        assert!(!project_policy_has_date("2026-05-19", "", "2026-05-19"));
        assert!(!project_policy_has_date(
            "2026-05-19",
            "{{broken {{current_date}}",
            "2026-05-19"
        ));
    }

    fn guidance(tools: &[&str], platform: &str) -> String {
        crate::prompt::builtin_prompt_catalog()
            .render(
                "blocks/tool-guidance.md",
                minijinja::context! { tools => minijinja::value::Serde(tools), platform },
            )
            .unwrap()
    }

    #[test]
    fn file_guidance_distinguishes_counts_previews_and_original_evidence() {
        let files = [
            "find_files",
            "read_file",
            "search_text",
            "edit_file",
            "write_file",
        ];
        let direct = guidance(&files, "linux");
        for name in files {
            assert!(direct.contains(&format!("Use `{name}` directly")));
        }
        for phrase in [
            r#"view:"count""#,
            "total_match_count",
            "scan_complete",
            "next_after",
            "`after`",
            "short preview",
            "start_line:41,limit:20",
            "next_start_line",
            "tail:20",
            "reread:true",
            "several known replacements",
            "quote the relevant original lines with a path and line number",
        ] {
            assert!(direct.contains(phrase), "{phrase}");
        }
        assert!(!direct.contains("run_js"));
        assert!(!direct.contains("await tools."));
    }

    #[test]
    fn command_guidance_matches_platform_and_output_access() {
        let shell_guidance = "only for shell-specific features or an explicit request";
        let tools = ["run_command", "run_js", "read_output"];
        let linux = guidance(&tools, "linux (x86_64)");
        assert!(linux.contains("call `run_command` directly"));
        assert!(linux.contains("each literal argument separately in `args`"));
        assert!(linux.contains("for await (const text of run.stdout.lines())"));
        assert!(linux.contains("run.capture_complete"));
        assert!(linux.contains("run.output_ref.id"));
        assert!(linux.contains(shell_guidance));
        assert!(linux.contains("On Linux"));
        assert!(!linux.contains("PowerShell"));
        assert!(!linux.contains("tools.read_file"));
        let windows = guidance(&tools, "windows (x86_64)");
        assert!(windows.contains("Reserve PowerShell"));
        assert!(windows.contains("npm.cmd"));
        assert!(windows.contains(r#"program:"node""#));
        assert!(!windows.contains("On Linux"));
        let command = guidance(&["run_command"], "windows");
        assert!(command.contains(shell_guidance));
        assert!(!command.contains("run_js"));
        let limited = guidance(&["run_command", "run_js"], "macos");
        assert!(!limited.contains("run.stdout"));
        assert!(!limited.contains("On Linux"));
        assert!(!limited.contains("PowerShell"));
    }

    #[test]
    fn script_examples_require_the_corresponding_reader() {
        let read_only = guidance(&["read_file"], "windows");
        let script_only = guidance(&["run_js"], "windows");
        assert!(read_only.contains("Use `read_file` directly"));
        assert!(!read_only.contains("offset"));
        assert!(script_only.contains("Use `run_js` for computation"));
        assert!(!script_only.contains("out.chunks()"));
        let saved_only = guidance(&["read_output", "run_js"], "linux");
        let file_script = guidance(&["read_file", "run_js"], "linux");
        for phrase in [
            "Reuse the output ID",
            "await (await tools.read_output({id})).json()",
            "const out = await tools.read_output({id})",
            "for await (const text of out.lines())",
            r#"for await (const line of out.line_records("stderr"))"#,
            "line.text",
            "line.offset",
            "out.chunks()",
            "capture_truncated",
            "cleanup_incomplete",
        ] {
            assert!(saved_only.contains(phrase), "{phrase}");
        }
        for phrase in [
            "const f = await tools.read_file({path})",
            "f.raw_text",
            "await f.json()",
        ] {
            assert!(file_script.contains(phrase), "{phrase}");
        }
        assert!(!saved_only.contains("tools.search_output"));
        assert!(
            guidance(&["read_output", "search_output", "run_js"], "linux")
                .contains("tools.search_output")
        );
        assert!(!saved_only.contains("run.stdout"));
        assert!(!saved_only.contains("tools.read_file"));
        assert!(file_script.contains("start with one `run_js`"));
        assert!(file_script.contains("Pass the path straight to `tools.read_file`"));
        let stream =
            "for await (const line of (await tools.read_file({path,stream:true})).lines())";
        assert!(file_script.contains(stream));
        assert!(file_script.contains("return {count}"));
        assert!(!file_script.contains("tools.read_output"));
        assert!(!file_script.contains("out.line_records("));
        assert!(!read_only.contains("run_js"));
        assert!(!read_only.contains("stream:true"));
        assert!(!script_only.contains("read_file"));
        for name in [
            "find_files",
            "search_text",
            "edit_file",
            "write_file",
            "run_command",
            "PowerShell",
            "output ID",
        ] {
            assert!(!read_only.contains(name));
            assert!(!script_only.contains(name));
        }
    }

    #[test]
    fn script_guidance_separates_scan_coverage_from_paging_and_version_checks() {
        let listing = guidance(&["run_js", "find_files"], "linux");
        for phrase in [
            "Use `entry_count` for the total",
            "await tools.find_files(query)",
            "page.paths",
            "if (!page.scan_complete) return {partial:true, count}",
            "if (!page.has_more) return {count}",
            "query.after = page.next_after",
        ] {
            assert!(listing.contains(phrase), "{phrase}");
        }
        assert!(!listing.contains("expected_version"));
        assert!(!listing.contains("tools.read_file"));
        for write in ["edit_file", "write_file", "remove_file"] {
            let script = guidance(&["run_js", write], "linux");
            assert!(script.contains("expected_version"));
            assert!(script.contains("Never retry an uncertain write"));
            assert!(!script.contains("tools.find_files"));
            assert!(!script.contains("tools.read_file"));
        }
        for (write, absent) in [("write_file", "edit_file"), ("edit_file", "write_file")] {
            let script = guidance(&["run_js", "read_file", write], "linux");
            assert!(script.contains("const file = await tools.read_file({path})"));
            assert!(script.contains(&format!("await tools.{write}(")));
            assert!(script.contains("expected_version:file.content_hash"));
            assert!(script.contains("saved.content_hash_after"));
            assert!(!script.contains(absent));
        }
        let search = guidance(&["run_js", "search_output"], "linux");
        assert!(search.contains("await tools.search_output({id,text})"));
        assert!(search.contains("even on empty pages"));
        assert!(search.contains("capture_complete"));
        assert!(!search.contains("tools.read_output"));
    }

    #[test]
    fn script_description_explains_the_runtime_without_assuming_host_tools() {
        let description = crate::prompt::builtin_prompt_catalog()
            .render(
                "tools/run-js.md",
                minijinja::context! { tools => vec!["run_js"] },
            )
            .unwrap();
        assert!(description.contains("standard JavaScript async function body"));
        assert!(description.contains("No import, require, Node.js globals or browser APIs"));
        assert!(description.contains("await tools[name](args)"));
        assert!(description.contains("return fields directly"));
        assert!(description.contains("throw an Error with status, tool, message"));
        assert!(description.contains("commit_state"));
        for name in [
            "tools.read_",
            "run_command",
            "tool_search",
            "call_tool",
            "mcp__",
        ] {
            assert!(!description.contains(name), "{name}");
        }
    }

    #[test]
    fn deferred_guidance_separates_discovery_top_level_calls_and_script_methods() {
        let direct = guidance(&["tool_search", "call_tool"], "linux");
        assert!(direct.contains("tool_search({query})"));
        assert!(direct.contains("tool_search({names:[name]})"));
        assert!(direct.contains("tool_search({source})"));
        assert!(direct.contains("input_schema"));
        assert!(direct.contains("call_tool({name,arguments})"));
        assert!(!direct.contains("tools.tool_search"));
        assert!(!direct.contains("run_js"));
        let script = guidance(&["tool_search", "run_js"], "linux");
        assert!(script.contains("await tools.tool_search({query})"));
        assert!(script.contains("found.tools"));
        assert!(script.contains("scriptable:true"));
        assert!(script.contains("await tools[name](args)"));
        assert!(script.contains(r#""data" in reply"#));
        assert!(script.contains("reply.data"));
        assert!(!script.contains("read_output"));
        assert!(!script.contains("mcp__"));
        let retained = guidance(&["tool_search", "run_js", "read_output"], "linux");
        assert!(retained.contains("reply.capture_complete"));
        assert!(retained.contains("reply.output_ref"));
        assert!(retained.contains("offset + bytes"));
        assert!(!script.contains("call_tool"));
        let all = guidance(&["tool_search", "call_tool", "run_js"], "linux");
        assert!(!all.contains("tools.call_tool"));
        let ordinary = guidance(&["run_js", "read_file", "read_output"], "linux");
        for name in ["tool_search", "call_tool", "mcp__", "github", "deferred"] {
            assert!(!ordinary.contains(name), "{name}");
        }
    }
}

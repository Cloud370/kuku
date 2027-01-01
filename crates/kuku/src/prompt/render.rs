use std::io::{self, Write};
use std::num::NonZeroUsize;
use std::sync::{Arc, LazyLock, Mutex};

use lru::LruCache;
use minijinja::{Environment, UndefinedBehavior, Value, syntax::SyntaxConfig};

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
            Ok(catalog.template_asset(name).map(|asset| asset.text.clone()))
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

pub(crate) fn render_runtime_date(catalog: &PromptCatalog, current_date: &str) -> Result<String> {
    catalog.renderer().render(
        "runtime/current-date.md",
        minijinja::context! { current_date },
    )
}

impl PromptRenderer {
    /// Capture the date when rendering the policy, before adding memory or
    /// other prelude messages. A date quoted in project instructions is data.
    pub(crate) fn project_policy(
        &self,
        facts: &Value,
        date: &str,
    ) -> Result<(String, Option<String>)> {
        const NAME: &str = "blocks/project-policy.md";
        let text = self.render(NAME, facts.clone())?;
        let rendered_date = if !date.is_empty() && text.contains(date) {
            // Let MiniJinja resolve conditions, filters and includes. A probe
            // that cannot render must not invalidate the real policy.
            // Keep truthiness and ISO date formatting intact for the probe.
            let other = if date == "2000-01-01" {
                "2000-01-02"
            } else {
                "2000-01-01"
            };
            let probe = minijinja::context! { current_date => other, ..facts.clone() };
            self.render(NAME, probe)
                .is_ok_and(|without| without.matches(date).count() < text.matches(date).count())
        } else {
            false
        };
        Ok((text, rendered_date.then(|| date.to_owned())))
    }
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
                        host => minijinja::context! { client_handles_approvals => false },
                        mode => if mode == "ask" { "Ask" } else { "Full" },
                        tools => vec!["run_js"],
                    },
                )
                .unwrap()
        };
        let ask = permission("ask");
        let full = permission("full");
        assert!(ask.contains("Current workspace permission mode: Ask."));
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
    fn custom_blocks_use_their_own_template_conditions() {
        let mut catalog = crate::prompt::builtin_prompt_catalog();
        catalog.blocks.get_mut("delegation").unwrap().text =
            "Use the available messaging tools.".into();
        let renderer = catalog.renderer();
        let text = renderer
            .render(
                "blocks/delegation.md",
                minijinja::context! { tools => vec!["send_message"] },
            )
            .unwrap();
        assert_eq!(text, "Use the available messaging tools.");
        let template =
            "Date: {{ current_date }}{% if models %} ({{ models | join(', ') }}){% endif %}";
        let date = render_project(
            template,
            minijinja::context! { current_date => "2026-05-19", models => Vec::<String>::new() },
        )
        .unwrap();
        assert_eq!(date, "Date: 2026-05-19");
        let with_models = render_project(
            template,
            minijinja::context! { current_date => "2026-05-19", models => vec!["fixture"] },
        )
        .unwrap();
        assert_eq!(with_models, "Date: 2026-05-19 (fixture)");
    }

    #[test]
    fn project_date_uses_rendered_conditions_and_ignores_incidental_dates() {
        let date = "2026-05-19";
        let mut catalog = crate::prompt::builtin_prompt_catalog();
        catalog.blocks.get_mut("project-policy").unwrap().text =
            "Policy\r\n{% if show %}Date: {{ current_date | trim }}{% endif %}\r\n{{ notes }}"
                .into();
        for show in [false, true] {
            let facts = minijinja::context! { current_date => date, show, notes => "notes dated 2026-05-19" };
            let (policy, rendered) = catalog.renderer().project_policy(&facts, date).unwrap();
            assert_eq!(rendered.as_deref(), show.then_some(date));
            assert!(policy.contains("notes dated 2026-05-19"));
        }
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
            "incomplete scans and skipped files",
            "final standalone `<kuku_page>`",
            "trailing slash",
            "`after`",
            "short preview",
            "start_line:41,limit:20",
            "suggested `start_line`",
            "tail:20",
            "reread:true",
            "several known replacements",
            "quote the relevant original lines with a path and line number",
        ] {
            assert!(direct.contains(phrase), "{phrase}");
        }
        assert!(!direct.contains("run_js"));
        assert!(!direct.contains("await tools."));
        assert!(!direct.contains("next_start_line"));
        assert!(guidance(&["read_file", "run_js"], "linux").contains("f.next_start_line"));
    }

    #[test]
    fn command_guidance_matches_platform_and_output_access() {
        let command = guidance(&["run_command"], "windows (x86_64)");
        for phrase in [
            "call `run_command` directly",
            r#"{"program":"git","args":["diff","--","notes 1.txt"]}"#,
            r#"{"program":"cargo","args":["test"]}"#,
            "each literal argument separately in `args` without shell quoting",
            "project's runtime and package manager",
            r#"{"program":"node","args":["script.js"]}"#,
            "project's virtual environment",
            "inherits the host environment",
            "only for shell-specific features or an explicit request",
            "prefer `pwsh` when installed",
            "$env:RUST_LOG='debug'; cargo test; exit $LASTEXITCODE",
            r#"{"program":"cmd.exe","args":["/D","/C","npm.cmd","--version"]}"#,
        ] {
            assert!(command.contains(phrase), "{phrase}");
        }
        assert!(!command.contains("run_js"));
        assert!(!command.contains("RUST_LOG=debug cargo test"));
        let tools = ["run_command", "run_js", "read_output"];
        for platform in ["linux (x86_64, ubuntu 24.04)", "macos (aarch64)"] {
            let text = guidance(&tools, platform);
            assert!(text.contains(r#"{"program":"sh","args":["-c","RUST_LOG=debug cargo test"]}"#));
            assert!(text.contains("for await (const text of run.stdout.lines())"));
            assert!(text.contains("run.capture_complete"));
            assert!(text.contains("run.output_ref.id"));
            for absent in ["PowerShell", "$env:", "cmd.exe", "tools.read_file"] {
                assert!(!text.contains(absent), "{platform}: {absent}");
            }
        }
        let limited = guidance(&["run_command", "run_js"], "unknown");
        assert!(limited.contains("Await each `tools.run_command` in order"));
        assert!(limited.contains("nonzero exit, incomplete capture or unmet condition"));
        for absent in ["run.stdout", "read_output", "PowerShell", "RUST_LOG"] {
            assert!(!limited.contains(absent), "{absent}");
        }
    }

    #[test]
    fn script_examples_require_the_corresponding_reader() {
        let read_only = guidance(&["read_file"], "windows");
        let script_only = guidance(&["run_js"], "windows");
        assert!(read_only.contains("Use `read_file` directly"));
        assert!(!read_only.contains("offset"));
        assert!(script_only.contains("Use `run_js` for computation"));
        assert!(script_only.contains("no Node.js APIs"));
        assert!(!script_only.contains("run_command"));
        assert!(!script_only.contains("combine scriptable calls"));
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
        assert!(file_script.contains("combine scriptable calls"));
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

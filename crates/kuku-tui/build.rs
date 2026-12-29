//! Validate the two catalogs together and expose checked accessors. Literal
//! messages are static strings. Only messages with arguments need Fluent at run time.
use std::collections::BTreeMap;
use std::fmt::Write;
use std::{env, fs, path::Path};

use fluent_syntax::ast::{Entry, Expression, InlineExpression, Pattern, PatternElement};

struct Message {
    text: Option<String>,
    args: Vec<String>,
}

fn variables(pattern: &Pattern<&str>, args: &mut Vec<String>) {
    for part in &pattern.elements {
        let PatternElement::Placeable { expression } = part else {
            continue;
        };
        let var = match expression {
            Expression::Inline(expr) => expr,
            Expression::Select { selector, variants } => {
                for variant in variants {
                    variables(&variant.value, args);
                }
                selector
            }
        };
        match var {
            InlineExpression::VariableReference { id } => {
                if !args.iter().any(|s| s == id.name) {
                    args.push(id.name.to_owned());
                }
            }
            InlineExpression::StringLiteral { .. } | InlineExpression::NumberLiteral { .. } => (),
            _ => panic!("use portable messages with explicit parameters"),
        }
    }
}

fn read(path: &Path, dynamic: &mut String) -> BTreeMap<String, Message> {
    let source = fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let resource = fluent_syntax::parser::parse(source.as_str())
        .unwrap_or_else(|(_, errors)| panic!("{}: {errors:?}", path.display()));
    let mut messages = BTreeMap::new();
    let mut retained = Vec::new();
    for entry in resource.body {
        match entry {
            Entry::Message(m) => {
                let key = m.id.name;
                assert!(
                    m.attributes.is_empty(),
                    "use a separate key for each context of {key}"
                );
                let value = m.value.as_ref().expect("a UI message requires a value");
                let text = value
                    .elements
                    .iter()
                    .map(|part| match part {
                        PatternElement::TextElement { value } => Some(*value),
                        _ => None,
                    })
                    .collect::<Option<String>>();
                let mut args = Vec::new();
                variables(value, &mut args);
                assert!(
                    text.is_some() || !args.is_empty(),
                    "literal messages require plain text for {key}"
                );
                if text.is_none() {
                    retained.push(Entry::Message(m));
                }
                assert!(
                    messages
                        .insert(key.to_owned(), Message { text, args })
                        .is_none(),
                    "duplicate key {key}"
                );
            }
            Entry::Comment(_) | Entry::GroupComment(_) | Entry::ResourceComment(_) => {}
            _ => panic!("unsupported entry in {}", path.display()),
        }
    }
    dynamic.push_str(&fluent_syntax::serializer::serialize(
        &fluent_syntax::ast::Resource { body: retained },
    ));
    dynamic.push('\n');
    messages
}

fn files(locale: &str) -> Vec<String> {
    let mut names = Vec::new();
    for folder in ["", "tui/"] {
        for item in fs::read_dir(format!("../../locales/{locale}/{folder}")).unwrap() {
            let item = item.unwrap();
            if item.path().extension().is_some_and(|s| s == "ftl") {
                names.push(format!("{folder}{}", item.file_name().to_string_lossy()));
            }
        }
    }
    names.sort();
    names
}

fn main() {
    println!("cargo:rerun-if-changed=../../locales");
    let paths = files("en");
    assert_eq!(paths, files("zh-CN"), "missing translation file");
    let mut out = String::from("impl Locale {\n");
    let (mut english, mut chinese) = (String::new(), String::new());
    let mut ids = std::collections::BTreeSet::new();
    for file in paths {
        if file == "tui/lab.ftl" && env::var_os("CARGO_FEATURE_UI_LAB").is_none() {
            continue;
        }
        let en = read(&Path::new("../../locales/en").join(&file), &mut english);
        let zh = read(&Path::new("../../locales/zh-CN").join(&file), &mut chinese);
        assert!(
            en.keys().eq(zh.keys()),
            "inconsistent message IDs in {file}"
        );
        for (id, msg) in en {
            let translated = &zh[&id];
            assert!(
                msg.args.len() == translated.args.len()
                    && msg.args.iter().all(|arg| translated.args.contains(arg)),
                "inconsistent arguments for {id}"
            );
            let name = id.replace('-', "_");
            assert!(
                ids.insert(name.clone()),
                "duplicate message ID {id} in {file}"
            );
            // Only Unix syncs the newly created credential directory's parent.
            if id == "setup-key-parent" {
                out.push_str("#[cfg(unix)]\n");
            }
            if let (Some(a), Some(b)) = (msg.text, &translated.text) {
                writeln!(&mut out,"pub(crate) fn {name}(self)->&'static str{{match self{{Self::En=>{a:?},Self::Zh=>{b:?}}}}}").unwrap();
            } else {
                let mut params = String::new();
                let mut init = String::new();
                for arg in msg.args {
                    let ident = arg.replace('-', "_");
                    write!(
                        &mut params,
                        ", {ident}: impl Into<fluent_bundle::FluentValue<'a>>"
                    )
                    .unwrap();
                    write!(&mut init, "args.set({arg:?},{ident});").unwrap();
                }
                writeln!(&mut out,"pub(crate) fn {name}<'a>(self{params})->String{{let mut args=fluent_bundle::FluentArgs::new();{init}self.format({id:?},&args)}}").unwrap();
            }
        }
    }
    out.push_str("}\n");
    writeln!(
        &mut out,
        "const EN: &str = {english:?};\nconst ZH: &str = {chinese:?};"
    )
    .unwrap();
    fs::write(
        Path::new(&env::var_os("OUT_DIR").unwrap()).join("messages.rs"),
        out,
    )
    .unwrap();
}

//! Presentation only. Bind a locale to each terminal operation, including its
//! callbacks, without changing the process locale or the Agent's response contract.
use fluent_bundle::{FluentArgs, FluentResource, concurrent::FluentBundle};
use serde::Deserialize;
use std::sync::OnceLock;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
pub(crate) enum Language {
    #[default]
    #[serde(rename = "auto")]
    System,
    #[serde(rename = "en")]
    English,
    #[serde(rename = "zh-CN")]
    Chinese,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "ui-lab", derive(serde::Serialize, Deserialize))]
pub(crate) enum Locale {
    #[default]
    En,
    Zh,
}

impl Language {
    pub(crate) const ALL: [Self; 3] = [Self::System, Self::Chinese, Self::English];

    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::System => "auto",
            Self::Chinese => "zh-CN",
            Self::English => "en",
        }
    }

    pub(crate) fn resolved(self, system: Locale) -> Locale {
        match self {
            Self::System => system,
            Self::Chinese => Locale::Zh,
            Self::English => Locale::En,
        }
    }
}

tokio::task_local! {static LOCALE: Locale;}

pub(crate) fn blocking<R, F>(task: F) -> tokio::task::JoinHandle<R>
where
    R: Send + 'static,
    F: FnOnce() -> R + Send + 'static,
{
    let locale = ui();
    tokio::task::spawn_blocking(move || locale.using(task))
}

pub(crate) fn ui() -> Locale {
    LOCALE.try_with(|l| *l).unwrap_or_default()
}

impl Locale {
    pub(crate) fn stop_source(self, source: kuku_client::StopSource) -> &'static str {
        use kuku_client::StopSource;
        match source {
            StopSource::User => self.stop_user(),
            StopSource::Agent => self.stop_agent(),
            StopSource::Host => self.stop_host(),
            StopSource::NewInput => self.stop_new_input(),
            StopSource::Timeout => self.stop_timeout(),
            StopSource::SessionClosed => self.stop_closed(),
            StopSource::Unknown => self.stop_unknown(),
        }
    }

    pub(crate) fn system() -> Self {
        Self::detect(sys_locale::get_locale().as_deref().unwrap_or_default())
    }

    fn detect(tag: &str) -> Self {
        let mut parts = tag.split(['-', '_', '.']);
        if parts.next().is_some_and(|s| s.eq_ignore_ascii_case("zh"))
            && !parts.any(|s| {
                ["tw", "hk", "mo", "hant"]
                    .iter()
                    .any(|v| s.eq_ignore_ascii_case(v))
            })
        {
            Self::Zh
        } else {
            Self::En
        }
    }

    pub(crate) fn using<R>(self, f: impl FnOnce() -> R) -> R {
        LOCALE.sync_scope(self, f)
    }

    pub(crate) async fn run<R>(self, work: impl Future<Output = R>) -> R {
        LOCALE.scope(self, work).await
    }

    fn messages(self) -> &'static FluentBundle<FluentResource> {
        type Catalog = OnceLock<FluentBundle<FluentResource>>;
        static ENGLISH: Catalog = OnceLock::new();
        static CHINESE: Catalog = OnceLock::new();
        let (store, id, sources) = match self {
            Self::En => (&ENGLISH, "en", EN),
            Self::Zh => (&CHINESE, "zh-CN", ZH),
        };
        store.get_or_init(|| {
            let mut bundle =
                FluentBundle::new_concurrent(vec![id.parse().expect("built-in locale")]);
            // Both supported UI languages are LTR. Invisible isolates would occupy
            // terminal cells on clients that don't implement the bidi algorithm.
            bundle.set_use_isolating(false);
            bundle
                .add_resource(
                    FluentResource::try_new(sources.to_owned()).expect("validated Fluent resource"),
                )
                .expect("unique message keys");
            bundle
        })
    }

    fn format(self, key: &'static str, args: &FluentArgs<'_>) -> String {
        let messages = self.messages();
        let mut errors = vec![];
        if let Some(msg) = messages.get_message(key)
            && let Some(pattern) = msg.value()
        {
            let value = messages.format_pattern(pattern, Some(args), &mut errors);
            if errors.is_empty() {
                return value.into_owned();
            }
        }
        if self == Self::Zh {
            Self::En.format(key, args)
        } else {
            key.to_owned()
        }
    }
}

include!(concat!(env!("OUT_DIR"), "/messages.rs"));

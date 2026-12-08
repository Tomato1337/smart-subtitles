use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Server { pub port: u16 }
impl Default for Server { fn default() -> Self { Self { port: 47800 } } }

/// Origins of Lampa instances allowed to POST /api/session; empty until the user adds their own.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Lampa { pub origins: Vec<String> }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Llm {
    /// "" = manual (baseUrl/apiKey/api below); otherwise a ProviderInfo.source.
    pub source: String,
    pub provider: String,
    pub model: String,
    pub base_url: String,
    pub api_key: String,
    pub api: crate::llm::providers::Api,
    /// Resolved at load/save from the source; never written to config.json or sent to the UI.
    #[serde(skip)]
    pub endpoint: crate::llm::providers::Endpoint,
}
impl Default for Llm {
    fn default() -> Self {
        Self {
            source: String::new(),
            provider: String::new(),
            model: "deepseek-flash".into(),
            base_url: "https://api.deepseek.com".into(),
            api_key: String::new(),
            api: Default::default(),
            endpoint: Default::default(),
        }
    }
}

/// One task's connection: empty `source` means the main `llm` settings.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct TaskLlm {
    pub source: String,
    pub provider: String,
    /// Empty = `llm.model`; allowed only on the main connection.
    pub model: String,
    pub effort: crate::llm::tasks::Effort,
    #[serde(skip)]
    pub endpoint: crate::llm::providers::Endpoint,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct LlmTasks {
    pub annotate: TaskLlm,
    pub explain: TaskLlm,
    pub draft: TaskLlm,
    pub chat: TaskLlm,
    pub cost: TaskLlm,
}
impl LlmTasks {
    pub fn get(&self, t: crate::llm::tasks::Task) -> &TaskLlm {
        use crate::llm::tasks::Task;
        match t {
            Task::Annotate => &self.annotate,
            Task::Explain => &self.explain,
            Task::Draft => &self.draft,
            Task::Chat => &self.chat,
            Task::Cost => &self.cost,
        }
    }

    fn get_mut(&mut self, t: crate::llm::tasks::Task) -> &mut TaskLlm {
        use crate::llm::tasks::Task;
        match t {
            Task::Annotate => &mut self.annotate,
            Task::Explain => &mut self.explain,
            Task::Draft => &mut self.draft,
            Task::Chat => &mut self.chat,
            Task::Cost => &mut self.cost,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct OpenSubtitles { pub api_key: String, pub username: String, pub password: String }

/// Consent of the dialog analysis: `auto` stops asking while the annotate model stays the same.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Annot {
    pub auto: bool,
    /// `Config::annot_model_key` of the model the user trusted; empty = nothing remembered.
    pub remembered_model: String,
}
impl Default for Annot {
    fn default() -> Self { Self { auto: true, remembered_model: String::new() } }
}

/// Ids accepted in `subtitles.sources`, in the default order.
pub const SUBTITLE_SOURCES: [&str; 4] = ["torrserver", "sidecar", "embedded", "opensubtitles"];

fn default_idle_opacity() -> f64 { 0.36 }

/// Sources the automatic subtitle search tries, in order; `[]` turns the automatic search off.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Subtitles {
    pub sources: Vec<String>,
    #[serde(default = "default_idle_opacity")]
    pub idle_opacity: f64,
}
impl Default for Subtitles {
    fn default() -> Self {
        Self {
            sources: SUBTITLE_SOURCES.iter().map(|s| s.to_string()).collect(),
            idle_opacity: default_idle_opacity(),
        }
    }
}

/// Optional companion service: CEFR level, its own image settings, script import.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Tutor { pub enabled: bool, pub root: String, pub api_url: String, pub use_image_settings: bool }
impl Default for Tutor {
    fn default() -> Self {
        Self {
            enabled: false,
            root: dirs::home_dir().unwrap_or_default().join("tutor").to_string_lossy().into_owned(),
            api_url: "http://127.0.0.1:4820".into(),
            use_image_settings: true,
        }
    }
}

/// Word/translation fields of one note type, for the known-words index.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "camelCase")]
pub struct IndexFields { pub word: String, pub translation: String }

/// Cards are written straight into Anki through AnkiConnect, with no tutor in between.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Anki {
    pub url: String,
    /// Target deck; created on the first card.
    pub deck: String,
    pub note_type: String,
    /// Anki field name -> source id (`""` = field left empty); a missing field is auto-mapped.
    pub fields: BTreeMap<String, String>,
    /// Tags of every added card, `{film}` becomes the film slug.
    pub tags: String,
    /// Decks the known-words index reads; `["*"]` = every deck, empty = only `deck`.
    pub index_decks: Vec<String>,
    /// Note type -> index fields override; a missing note type is auto-detected.
    pub index_fields: BTreeMap<String, IndexFields>,
    /// Word audio through edge-tts.
    pub tts: bool,
    pub tts_voice: String,
    /// "none" | "clip" | "tts"
    pub sentence_audio: String,
    /// Cut the movie clip at all: off means no clip, no ClipText/ClipSource and no clip audio.
    pub clip: bool,
    pub sync_after_add: bool,
    /// Add a card for the clicked word without a preview dialog: a five-second window to cancel.
    pub quick_add: bool,
}
impl Default for Anki {
    fn default() -> Self {
        Self {
            url: "http://127.0.0.1:8765".into(),
            deck: "Learning English".into(),
            note_type: crate::anki::note_type::BUILTIN_NAME.into(),
            fields: BTreeMap::new(),
            tags: "vocab smartsubs smartsubs::{film}".into(),
            index_decks: vec!["*".into()],
            index_fields: BTreeMap::new(),
            tts: true,
            tts_voice: "en-US-GuyNeural".into(),
            sentence_audio: "none".into(),
            clip: true,
            sync_after_add: true,
            quick_add: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImagesOpenai { pub base_url: String, pub api_key: String, pub model: String, pub size: String }
impl Default for ImagesOpenai {
    fn default() -> Self {
        Self { base_url: "https://api.openai.com/v1".into(), api_key: String::new(), model: "gpt-image-1".into(), size: "1024x1024".into() }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImagesRunware { pub api_key: String, pub model: String }
impl Default for ImagesRunware {
    fn default() -> Self { Self { api_key: String::new(), model: "runware:400@2".into() } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImagesGemini { pub api_key: String, pub model: String }
impl Default for ImagesGemini {
    fn default() -> Self { Self { api_key: String::new(), model: "gemini-2.5-flash-image".into() } }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct ImagesOmp { pub model: String, pub agent_model: String }
impl Default for ImagesOmp {
    fn default() -> Self { Self { model: String::new(), agent_model: "anthropic/claude-haiku-5-5".into() } }
}

/// AI pictures for the cards: one backend at a time, the others keep their saved settings.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Images {
    /// "none" | "openai" | "runware" | "gemini" | "omp"
    pub backend: String,
    /// Backends tried in this order after the primary one; empty = primary only.
    pub fallbacks: Vec<String>,
    /// Appended to every prompt as ". Style: {style}".
    pub style: String,
    pub openai: ImagesOpenai,
    pub runware: ImagesRunware,
    pub gemini: ImagesGemini,
    pub omp: ImagesOmp,
}
impl Default for Images {
    fn default() -> Self {
        Self { backend: "none".into(), fallbacks: Vec::new(), style: String::new(), openai: Default::default(), runware: Default::default(), gemini: Default::default(), omp: Default::default() }
    }
}

/// Basic-auth credentials for a TorrServer behind a reverse proxy (e.g. https://example.com/tor).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Torrserver { pub base_url: String, pub username: String, pub password: String }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Ffmpeg { pub vaapi_device: String }
impl Default for Ffmpeg { fn default() -> Self { Self { vaapi_device: "/dev/dri/renderD128".into() } } }

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Learner { pub cefr: String }
impl Default for Learner { fn default() -> Self { Self { cefr: "A2".into() } } }

/// GitHub release update checks: background check on startup and an optional skipped version.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Updates {
    pub auto_check: bool,
    pub skipped_version: String,
}
impl Default for Updates {
    fn default() -> Self {
        Self { auto_check: true, skipped_version: String::new() }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub server: Server,
    pub lampa: Lampa,
    pub llm: Llm,
    /// Per-task provider/model/effort; `Config` has no `rename_all`, so the camelCase key is explicit.
    #[serde(rename = "llmTasks")]
    pub llm_tasks: LlmTasks,
    pub opensubtitles: OpenSubtitles,
    pub subtitles: Subtitles,
    pub annot: Annot,
    pub tutor: Tutor,
    pub anki: Anki,
    pub images: Images,
    pub torrserver: Torrserver,
    pub ffmpeg: Ffmpeg,
    pub learner: Learner,
    pub updates: Updates,
}

pub fn config_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("smart-subtitle")
}
pub fn cache_dir() -> PathBuf {
    dirs::cache_dir().unwrap_or_else(|| PathBuf::from(".")).join("smart-subtitle")
}
pub fn agent_token_path() -> PathBuf {
    config_dir().join("agent.token")
}

/// Loads the per-install agent bearer token from `agent.token` (mode 0600 on Unix),
/// generating and atomically persisting a new high-entropy token if missing or empty.
pub fn load_or_create_agent_token() -> anyhow::Result<String> {
    let path = agent_token_path();
    let dir = path.parent().unwrap_or_else(|| std::path::Path::new("."));
    load_or_create_agent_token_in(dir)
}

pub(crate) fn load_or_create_agent_token_in(dir: &std::path::Path) -> anyhow::Result<String> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join("agent.token");
    if let Ok(raw) = std::fs::read_to_string(&path) {
        let tok = raw.trim();
        if tok.len() >= 32 && tok.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_')) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
            }
            return Ok(tok.to_string());
        }
    }
    let token = format!("{}{}", uuid::Uuid::new_v4().simple(), uuid::Uuid::new_v4().simple());
    let tmp = dir.join(format!("agent.token.tmp.{}", uuid::Uuid::new_v4().simple()));
    write_private_file(&tmp, token.as_bytes())?;
    std::fs::rename(&tmp, &path)?;
    Ok(token)
}

fn write_private_file(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let mut f = opts.open(path)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

impl Config {
    /// Loads config.json, creating it with defaults when missing.
    pub fn load() -> anyhow::Result<Self> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        let path = dir.join("config.json");
        let mut cfg: Config = if path.exists() {
            serde_json::from_slice(&std::fs::read(&path)?)?
        } else {
            let c = Config::default();
            write_private_file(&path, &serde_json::to_vec_pretty(&c)?)?;
            c
        };
        cfg.resolve_llm();
        Ok(cfg)
    }

    /// Writes config.json atomically, readable only by the owner (it holds API keys and passwords).
    pub fn save(&self) -> anyhow::Result<()> {
        let dir = config_dir();
        std::fs::create_dir_all(&dir)?;
        let tmp = dir.join("config.json.tmp");
        write_private_file(&tmp, &serde_json::to_vec_pretty(self)?)?;
        std::fs::rename(&tmp, dir.join("config.json"))?;
        Ok(())
    }

    /// Adds Basic-auth userinfo to URLs under torrserver.baseUrl so ffmpeg/ffprobe/reqwest can read them.
    /// URLs that already carry credentials, or lie elsewhere, are returned unchanged.
    pub fn with_auth(&self, url: &str) -> String {
        let t = &self.torrserver;
        if t.base_url.is_empty() || t.username.is_empty() {
            return url.to_string();
        }
        let Ok(base) = url::Url::parse(&t.base_url) else {
            return url.to_string();
        };
        if !matches!(base.scheme(), "http" | "https") || base.host_str().is_none() {
            return url.to_string();
        }
        let Ok(mut u) = url::Url::parse(url) else {
            return url.to_string();
        };
        let same_origin = u.scheme() == base.scheme()
            && u.host_str() == base.host_str()
            && u.port_or_known_default() == base.port_or_known_default();
        if !same_origin {
            return url.to_string();
        }
        let base_path = base.path().trim_end_matches('/');
        if !base_path.is_empty() {
            let p = u.path();
            let path_matches = p == base_path
                || (p.starts_with(base_path) && p.as_bytes().get(base_path.len()) == Some(&b'/'));
            if !path_matches {
                return url.to_string();
            }
        }
        if !u.username().is_empty() || u.password().is_some() {
            return url.to_string();
        }
        if u.set_username(&t.username).is_err() || u.set_password(Some(&t.password)).is_err() {
            return url.to_string();
        }
        u.to_string()
    }

    /// Re-reads the referenced provider from the agent's own files, so a rotated key is picked up.
    pub fn resolve_llm(&mut self) {
        let roots = crate::llm::providers::Roots::from_env();
        match crate::llm::providers::endpoint_for(&roots, &self.llm) {
            Some(ep) => self.llm.endpoint = ep,
            None => {
                crate::logs::log("llm", &format!("провайдер {}/{} не найден", self.llm.source, self.llm.provider));
                self.llm.endpoint = Default::default();
            }
        }
        for task in crate::llm::tasks::Task::ALL {
            let t = self.llm_tasks.get_mut(task);
            if t.source.is_empty() {
                t.endpoint = Default::default();
                continue;
            }
            let llm = Llm { source: t.source.clone(), provider: t.provider.clone(), ..Default::default() };
            match crate::llm::providers::endpoint_for(&roots, &llm) {
                Some(ep) => t.endpoint = ep,
                None => {
                    crate::logs::log("llm", &format!("провайдер {}/{} для задачи {} не найден", t.source, t.provider, task.key()));
                    t.endpoint = Default::default();
                }
            }
        }
    }

    /// Provider, model and effort one call of `task` uses; the main connection unless the task overrides it.
    pub fn target(&self, task: crate::llm::tasks::Task) -> crate::llm::tasks::Target {
        let t = self.llm_tasks.get(task);
        if t.source.is_empty() {
            crate::llm::tasks::Target {
                task,
                source: self.llm.source.clone(),
                provider: self.llm.provider.clone(),
                model: if t.model.is_empty() { self.llm.model.clone() } else { t.model.clone() },
                effort: t.effort,
                endpoint: self.llm.endpoint.clone(),
            }
        } else {
            crate::llm::tasks::Target {
                task,
                source: t.source.clone(),
                provider: t.provider.clone(),
                model: t.model.clone(),
                effort: t.effort,
                endpoint: t.endpoint.clone(),
            }
        }
    }

    pub fn llm_enabled(&self) -> bool { !self.llm.endpoint.api_key.is_empty() }
    pub fn opensubtitles_enabled(&self) -> bool { !self.opensubtitles.api_key.is_empty() }

    /// Identity of the model the annotate task uses: the remembered "analyze without asking"
    /// consent only holds while this stays the same.
    pub fn annot_model_key(&self) -> String {
        let t = self.target(crate::llm::tasks::Task::Annotate);
        if t.source.is_empty() {
            format!("{} {}", t.endpoint.base_url, t.model)
        } else {
            format!("{}/{}/{}", t.source, t.provider, t.model)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn partial_json_fills_defaults() {
        let mut c: Config = serde_json::from_str(r#"{"llm":{"apiKey":"k"}}"#).unwrap();
        c.resolve_llm();
        assert_eq!(c.llm.api_key, "k");
        assert_eq!(c.llm.model, "deepseek-flash");
        assert_eq!(c.server.port, 47800);
        // A config.json from before per-task models: every task follows the main connection.
        let t = c.target(crate::llm::tasks::Task::Annotate);
        assert_eq!(t.model, "deepseek-flash");
        assert_eq!(t.effort, crate::llm::tasks::Effort::Off);
        assert!(c.llm_enabled());
        assert!(!c.opensubtitles_enabled());
    }

    #[test]
    fn task_settings_round_trip_in_camel_case() {
        let c: Config = serde_json::from_str(
            r#"{"llmTasks":{"chat":{"source":"omp","provider":"apinebula-claude","model":"claude-sonnet-5-5","effort":"medium"}}}"#,
        )
        .unwrap();
        assert_eq!(c.llm_tasks.chat.effort, crate::llm::tasks::Effort::Medium);
        assert_eq!(c.llm_tasks.annotate.source, "");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["llmTasks"]["chat"]["source"], "omp");
        assert_eq!(v["llmTasks"]["chat"]["effort"], "medium");
        assert!(v["llmTasks"]["chat"].get("endpoint").is_none());
    }

    #[test]
    fn quick_add_and_image_fallbacks_default_off() {
        // A config.json written before these fields existed keeps loading.
        let c: Config = serde_json::from_str(r#"{"images":{"backend":"runware","runware":{"apiKey":"r"}}}"#).unwrap();
        assert!(!c.anki.quick_add);
        assert!(c.images.fallbacks.is_empty());
        assert_eq!(c.images.backend, "runware");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["anki"]["quickAdd"], false);
        assert_eq!(v["images"]["fallbacks"], serde_json::json!([]));
    }

    #[test]
    fn annot_consent_defaults_and_model_key() {
        let mut c: Config = serde_json::from_str(r#"{"llm":{"apiKey":"k"}}"#).unwrap();
        c.resolve_llm();
        // Nothing remembered yet, and asking is on by default.
        assert!(c.annot.auto);
        assert!(c.annot.remembered_model.is_empty());
        assert_eq!(c.annot_model_key(), "https://api.deepseek.com deepseek-flash");
        // A task-level connection is named by source/provider/model, not by its endpoint.
        let t: Config = serde_json::from_str(
            r#"{"llmTasks":{"annotate":{"source":"omp","provider":"apinebula-claude","model":"claude-sonnet-5-5"}}}"#,
        )
        .unwrap();
        assert_eq!(t.annot_model_key(), "omp/apinebula-claude/claude-sonnet-5-5");
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["annot"]["auto"], true);
        assert_eq!(v["annot"]["rememberedModel"], "");
    }

    #[test]
    fn auth_injected_only_under_base_url() {
        let c: Config = serde_json::from_str(r#"{"torrserver":{"baseUrl":"https://h.example/tor","username":"admin","password":"p$%w"}}"#).unwrap();
        let u = c.with_auth("https://h.example/tor/stream/x.mkv?link=a&index=1");
        let p = url::Url::parse(&u).unwrap();
        assert_eq!(p.username(), "admin");
        assert_eq!(percent_decode(p.password().unwrap()), "p$%w");
        assert_eq!(c.with_auth("https://other.example/tor/x"), "https://other.example/tor/x");
        assert_eq!(c.with_auth("http://127.0.0.1:8095/stream/x"), "http://127.0.0.1:8095/stream/x");
        // Lookalike path prefix and scheme downgrade must not receive credentials.
        assert_eq!(c.with_auth("https://h.example/tor-evil/stream/x"), "https://h.example/tor-evil/stream/x");
        assert_eq!(c.with_auth("http://h.example/tor/stream/x"), "http://h.example/tor/stream/x");
    }

    #[test]
    fn with_auth_rejects_lookalike_domains_and_port_prefixes() {
        let c_host: Config = serde_json::from_str(r#"{"torrserver":{"baseUrl":"http://ts.local","username":"u","password":"secret"}}"#).unwrap();
        assert_eq!(c_host.with_auth("http://ts.local.attacker.example/sub.srt"), "http://ts.local.attacker.example/sub.srt");
        assert!(c_host.with_auth("http://ts.local/sub.srt").starts_with("http://u:secret@ts.local/"));
        assert!(c_host.with_auth("http://ts.local:80/sub.srt").starts_with("http://u:secret@ts.local/"));

        let c_port: Config = serde_json::from_str(r#"{"torrserver":{"baseUrl":"http://127.0.0.1:80","username":"u","password":"secret"}}"#).unwrap();
        assert_eq!(c_port.with_auth("http://127.0.0.1:8090/stream/x"), "http://127.0.0.1:8090/stream/x");
        assert!(c_port.with_auth("http://127.0.0.1/stream/x").starts_with("http://u:secret@127.0.0.1/"));
    }

    #[test]
    fn agent_token_persists_with_owner_only_permissions() {
        let dir = std::env::temp_dir().join(format!("ss-token-{}", uuid::Uuid::new_v4()));
        let t1 = load_or_create_agent_token_in(&dir).unwrap();
        assert!(t1.len() >= 64);
        assert_eq!(load_or_create_agent_token_in(&dir).unwrap(), t1);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("agent.token")).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        // Empty/corrupted token file is regenerated.
        std::fs::write(dir.join("agent.token"), "short\n").unwrap();
        let t2 = load_or_create_agent_token_in(&dir).unwrap();
        assert_ne!(t2, "short");
        assert!(t2.len() >= 64);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn subtitles_idle_opacity_defaults_for_partial_old_json() {
        let c: Config = serde_json::from_str(r#"{"subtitles":{"sources":["sidecar"]}}"#).unwrap();
        assert_eq!(c.subtitles.sources, vec!["sidecar"]);
        assert_eq!(c.subtitles.idle_opacity, 0.36);
        let v = serde_json::to_value(&c).unwrap();
        assert_eq!(v["subtitles"]["idleOpacity"], 0.36);
    }

    #[test]
    fn updates_defaults_for_old_json_and_round_trips_camel_case() {
        // An older config.json without `updates` keeps loading with autoCheck enabled.
        let old: Config = serde_json::from_str(r#"{"server":{"port":47800}}"#).unwrap();
        assert!(old.updates.auto_check);
        assert!(old.updates.skipped_version.is_empty());

        let partial: Config = serde_json::from_str(r#"{"updates":{"autoCheck":false}}"#).unwrap();
        assert!(!partial.updates.auto_check);
        assert!(partial.updates.skipped_version.is_empty());

        let full: Config = serde_json::from_str(r#"{"updates":{"autoCheck":false,"skippedVersion":"0.6.0"}}"#).unwrap();
        assert!(!full.updates.auto_check);
        assert_eq!(full.updates.skipped_version, "0.6.0");
        let v = serde_json::to_value(&full).unwrap();
        assert_eq!(v["updates"]["autoCheck"], false);
        assert_eq!(v["updates"]["skippedVersion"], "0.6.0");
    }

    fn percent_decode(s: &str) -> String {
        url::form_urlencoded::parse(format!("k={s}").as_bytes()).next().unwrap().1.into_owned()
    }
}

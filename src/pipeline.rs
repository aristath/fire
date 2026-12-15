//! fire's AI pipeline mechanism — chains of agent sessions linked by files.
//!
//! A pipeline is *data*, not code: a JSON file in the pipelines directory
//! (default `pipelines/`) declaring named *chains*. A chain has a working
//! directory, ordered *stages*, a final artifact, and a freshness window. A
//! stage is one agent session: a prompt file (fire's, in the repo) tells the
//! agent what to do, the agent works inside the stage's working directory and
//! writes *artifacts*, and fire validates those artifacts before anything
//! else moves on. Nothing here knows what any stage means — the content lives
//! in the prompt files and schemas, and changes without touching this code.
//!
//! Chains whose working directory carries an instance parameter
//! (`securities/{{symbol}}`) run once per instance — one per security from
//! the `securities` table, or an explicit list. Plain chains (`portfolio/`)
//! run once per cycle. A chain may gate on other chains being fresh for
//! every instance via `requires_all`; required chains must be declared
//! earlier in the file.
//!
//! Due-ness is what is on disk: a chain instance is due when its final
//! artifact is missing or older than the chain's freshness window, so a
//! failed stage needs no retry state — the next cycle simply retries it. An
//! artifact that fails validation is *deleted*, so staleness alone marks the
//! chain due again. Every event is appended to `run.log` at the workspace
//! root; each agent session's transcript lands in `agent-logs/`.

use std::collections::{BTreeSet, HashMap};
use std::fmt;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OpenFlags};
use serde::Deserialize;

use crate::agent::{AgentBackend, PiBackend};
use crate::scheduler::{Job, Requirement};

/// The `pipeline_cycle` job cadence: hourly. Each run does whatever is due
/// (often nothing), and the per-job timeout below bounds one run.
const CYCLE_INTERVAL: Duration = Duration::from_secs(60 * 60);
/// One full cycle is many agent sessions and can run for hours.
const CYCLE_TIMEOUT: Duration = Duration::from_secs(12 * 60 * 60);
/// How long one agent session may take before it is killed.
pub const DEFAULT_STAGE_TIMEOUT: Duration = Duration::from_secs(30 * 60);

/// Why the pipeline machinery (not an agent session) refused to do something.
/// Stage failures are *not* this — they are logged, isolated, and retried by
/// staleness on the next cycle.
#[derive(Debug)]
pub enum PipelineError {
    Io(std::io::Error),
    Db(rusqlite::Error),
    /// A definition file failed to parse.
    Json(String),
    /// A definition file parsed but is not valid.
    Definition(String),
}

impl fmt::Display for PipelineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PipelineError::Io(e) => write!(f, "i/o error: {e}"),
            PipelineError::Db(e) => write!(f, "database error: {e}"),
            PipelineError::Json(m) => write!(f, "pipeline definition parse error: {m}"),
            PipelineError::Definition(m) => write!(f, "pipeline definition error: {m}"),
        }
    }
}

impl std::error::Error for PipelineError {}
impl From<std::io::Error> for PipelineError {
    fn from(e: std::io::Error) -> Self {
        PipelineError::Io(e)
    }
}
impl From<rusqlite::Error> for PipelineError {
    fn from(e: rusqlite::Error) -> Self {
        PipelineError::Db(e)
    }
}

// ---------------------------------------------------------------------------
// Definitions (data)
// ---------------------------------------------------------------------------

/// A pipeline definition, as written in one JSON file.
#[derive(Debug, Deserialize)]
struct PipelineDef {
    name: String,
    chains: Vec<ChainDef>,
}

#[derive(Debug, Deserialize)]
struct ChainDef {
    id: String,
    /// Relative to the workspace root; may carry exactly one `{{parameter}}`.
    workdir: String,
    /// The artifact (relative to the workdir) whose freshness marks the chain
    /// instance done.
    final_artifact: String,
    /// How long a final artifact stays fresh, e.g. `"168h"`, `"7d"`.
    freshness: String,
    /// Explicit instances; mutually exclusive with `instances_from`.
    #[serde(default)]
    instances: Option<Vec<String>>,
    /// Instance source; today only `"securities"` (the symbols fire holds).
    #[serde(default)]
    instances_from: Option<String>,
    /// Chain ids that must be fresh for *every* instance before this runs.
    #[serde(default)]
    requires_all: Vec<String>,
    stages: Vec<StageDef>,
}

#[derive(Debug, Deserialize)]
struct StageDef {
    id: String,
    /// Prompt file, relative to the pipelines directory.
    prompt: String,
    /// Artifacts the stage must produce in the workdir.
    #[serde(default)]
    produces: Vec<ArtifactDef>,
}

#[derive(Debug, Clone, Deserialize)]
struct ArtifactDef {
    name: String,
    /// `"markdown"` (exists, non-empty) or `"json"` (schema-validated).
    kind: String,
    /// JSON Schema file, relative to the pipelines directory; required for
    /// `"json"` artifacts.
    #[serde(default)]
    schema: Option<String>,
}

// ---------------------------------------------------------------------------
// Runtime view (validated)
// ---------------------------------------------------------------------------

#[derive(Debug)]
struct RuntimePipeline {
    name: String,
    chains: Vec<RuntimeChain>,
}

#[derive(Debug)]
struct RuntimeChain {
    id: String,
    workdir: String,
    /// The single `{{parameter}}` the workdir carries, if any.
    param: Option<String>,
    final_artifact: String,
    freshness: Duration,
    instances: Option<Vec<String>>,
    requires_all: Vec<String>,
    stages: Vec<RuntimeStage>,
}

#[derive(Debug)]
struct RuntimeStage {
    id: String,
    /// Prompt text, loaded at definition time so a broken file is a
    /// configuration error, not a mid-run surprise.
    prompt: String,
    produces: Vec<ArtifactDef>,
    /// Schemas for `"json"` artifacts, parallel to `produces` (`None` for
    /// markdown).
    schemas: Vec<Option<serde_json::Value>>,
}

// ---------------------------------------------------------------------------
// Loading and validation
// ---------------------------------------------------------------------------

/// A path component the machinery will accept: conservative charset, no
/// traversal, no absolute paths. Chain ids, working directories, artifact
/// names, and instance values all pass through this — instance values come
/// from the broker, so they are data, not trust.
fn safe_component(s: &str) -> bool {
    !s.is_empty()
        && !s.starts_with('/')
        && s.split('/').all(|c| {
            c != "."
                && c != ".."
                && !c.is_empty()
                && c.bytes().all(
                    |b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'),
                )
        })
}

/// An instance value (a symbol, an explicit list entry) must be exactly one
/// safe path component — no nesting, no traversal.
fn safe_single(s: &str) -> bool {
    !s.contains('/') && safe_component(s)
}

/// A workdir template is safe if it stays a safe path once an instance is
/// substituted — the `{{param}}` token itself is exempt from the charset,
/// because instance values are validated separately (at load for explicit
/// lists, at run time for broker-sourced symbols).
fn safe_template(s: &str, param: Option<&str>) -> bool {
    match param {
        Some(p) => safe_component(&s.replace(&format!("{{{{{p}}}}}"), "X")),
        None => safe_component(s),
    }
}

/// The parameters a template string carries: none, or exactly one distinct
/// name. Malformed templates are an error, not a guess.
fn template_params(s: &str) -> Result<Option<String>, PipelineError> {
    let mut names = BTreeSet::new();
    let mut rest = s;
    while let Some(open) = rest.find("{{") {
        let after = &rest[open + 2..];
        let close = after
            .find("}}")
            .ok_or_else(|| PipelineError::Definition(format!("malformed template '{s}'")))?;
        let name = after[..close].trim();
        if name.is_empty() {
            return Err(PipelineError::Definition(format!(
                "empty template name in '{s}'"
            )));
        }
        names.insert(name.to_string());
        rest = &after[close + 2..];
    }
    if names.len() > 1 {
        return Err(PipelineError::Definition(format!(
            "more than one parameter in '{s}'"
        )));
    }
    Ok(names.into_iter().next())
}

/// Substitute the chain's parameter everywhere it occurs.
fn render(template: &str, param: Option<&str>, value: &str) -> String {
    match param {
        Some(p) => template.replace(&format!("{{{{{p}}}}}"), value),
        None => template.to_string(),
    }
}

/// `"168h"`, `"90m"`, `"7d"`, `"30s"` — or bare seconds.
fn parse_duration(spec: &str) -> Result<Duration, PipelineError> {
    let spec = spec.trim();
    let split = spec
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| PipelineError::Definition(format!("bad duration '{spec}'")))?;
    let (num, unit) = spec.split_at(split);
    let n: u64 = num
        .parse()
        .map_err(|_| PipelineError::Definition(format!("bad duration '{spec}'")))?;
    let per_unit = match unit {
        "" | "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86400,
        _ => {
            return Err(PipelineError::Definition(format!(
                "bad duration unit in '{spec}'"
            )))
        }
    };
    Ok(Duration::from_secs(n * per_unit))
}

/// Load every `*.json` pipeline definition in `dir`, fully validated.
/// An empty or missing directory is a valid state (nothing to do yet).
fn load_pipelines(dir: &Path) -> Result<Vec<RuntimePipeline>, PipelineError> {
    let mut files = Vec::new();
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(PipelineError::Io(e)),
    };
    for entry in entries {
        let path = entry.map_err(PipelineError::Io)?.path();
        if path.extension().is_some_and(|x| x == "json") {
            files.push(path);
        }
    }
    files.sort();

    let mut out = Vec::new();
    for file in files {
        let where_is = file.display().to_string();
        let text = fs::read_to_string(&file).map_err(PipelineError::Io)?;
        let def: PipelineDef = serde_json::from_str(&text)
            .map_err(|e| PipelineError::Json(format!("{where_is}: {e}")))?;
        out.push(validate_pipeline(&def, &where_is, dir)?);
    }
    Ok(out)
}

/// Check a parsed definition and build the runtime view. Every failure
/// carries the file it came from.
fn validate_pipeline(
    def: &PipelineDef,
    where_is: &str,
    pipelines_dir: &Path,
) -> Result<RuntimePipeline, PipelineError> {
    if !safe_component(&def.name) {
        return Err(PipelineError::Definition(format!(
            "{where_is}: bad pipeline name '{}'",
            def.name
        )));
    }
    let mut declared: BTreeSet<String> = BTreeSet::new();
    let mut chains = Vec::new();
    for chain in &def.chains {
        let ctx = format!("{where_is}: chain '{}'", chain.id);
        if !safe_component(&chain.id) {
            return Err(PipelineError::Definition(format!("{ctx}: bad id")));
        }
        if !declared.insert(chain.id.clone()) {
            return Err(PipelineError::Definition(format!("{ctx}: duplicate id")));
        }
        if !safe_component(&chain.final_artifact) {
            return Err(PipelineError::Definition(format!(
                "{ctx}: unsafe final_artifact '{}'",
                chain.final_artifact
            )));
        }
        let freshness = parse_duration(&chain.freshness)
            .map_err(|e| PipelineError::Definition(format!("{ctx}: {e}")))?;

        // Gating: required chains must already be declared, so a valid file
        // always runs its dependencies first.
        for req in &chain.requires_all {
            if !declared.contains(req) {
                return Err(PipelineError::Definition(format!(
                    "{ctx}: requires '{req}', which is not declared earlier"
                )));
            }
        }

        let param = template_params(&chain.workdir)
            .map_err(|e| PipelineError::Definition(format!("{where_is}: {e}")))?;
        if !safe_template(&chain.workdir, param.as_deref()) {
            return Err(PipelineError::Definition(format!(
                "{ctx}: unsafe workdir '{}'",
                chain.workdir
            )));
        }
        if param.is_some() {
            match (&chain.instances, &chain.instances_from) {
                (Some(_), Some(_)) => {
                    return Err(PipelineError::Definition(format!(
                        "{ctx}: has both instances and instances_from"
                    )))
                }
                (None, None) => {
                    return Err(PipelineError::Definition(format!(
                        "{ctx}: is parameterized but has no instances or instances_from"
                    )))
                }
                _ => {}
            }
        } else if chain.instances.is_some() {
            return Err(PipelineError::Definition(format!(
                "{ctx}: has instances but no parameter in its workdir"
            )));
        }
        if let Some(list) = &chain.instances {
            if list.is_empty() {
                return Err(PipelineError::Definition(format!(
                    "{ctx}: empty instances list"
                )));
            }
            for value in list {
                if !safe_single(value) {
                    return Err(PipelineError::Definition(format!(
                        "{ctx}: unsafe instance value '{value}'"
                    )));
                }
            }
        }
        if let Some(src) = &chain.instances_from {
            if src != "securities" {
                return Err(PipelineError::Definition(format!(
                    "{ctx}: unknown instances_from '{src}'"
                )));
            }
        }

        let mut seen_stages: BTreeSet<String> = BTreeSet::new();
        let mut stages = Vec::new();
        for stage in &chain.stages {
            let ctx = format!("{ctx}: stage '{}'", stage.id);
            if !safe_component(&stage.id) {
                return Err(PipelineError::Definition(format!("{ctx}: bad id")));
            }
            if !seen_stages.insert(stage.id.clone()) {
                return Err(PipelineError::Definition(format!("{ctx}: duplicate id")));
            }
            if !safe_component(&stage.prompt) {
                return Err(PipelineError::Definition(format!(
                    "{ctx}: unsafe prompt path"
                )));
            }
            let prompt = fs::read_to_string(pipelines_dir.join(&stage.prompt))
                .map_err(|e| PipelineError::Definition(format!("{ctx}: prompt unreadable: {e}")))?;
            // A prompt may use the chain's parameter — and nothing else.
            let prompt_params = template_params(&prompt)
                .map_err(|e| PipelineError::Definition(format!("{ctx}: {e}")))?;
            match (prompt_params, param.as_ref()) {
                (Some(p), Some(c)) if p == *c => {}
                (Some(p), None) => {
                    return Err(PipelineError::Definition(format!(
                        "{ctx}: prompt uses parameter '{p}' but the chain has none"
                    )))
                }
                (Some(p), Some(c)) => {
                    return Err(PipelineError::Definition(format!(
                        "{ctx}: prompt uses parameter '{p}' but the chain's is '{c}'"
                    )))
                }
                (None, _) => {}
            }
            let mut schemas = Vec::new();
            for artifact in &stage.produces {
                let ctx = format!("{ctx}: artifact '{}'", artifact.name);
                if !safe_component(&artifact.name) {
                    return Err(PipelineError::Definition(format!("{ctx}: unsafe name")));
                }
                match artifact.kind.as_str() {
                    "markdown" => schemas.push(None),
                    "json" => {
                        let schema_path = artifact.schema.as_ref().ok_or_else(|| {
                            PipelineError::Definition(format!("{ctx}: json artifact has no schema"))
                        })?;
                        if !safe_component(schema_path) {
                            return Err(PipelineError::Definition(format!(
                                "{ctx}: unsafe schema path"
                            )));
                        }
                        let schema_text = fs::read_to_string(pipelines_dir.join(schema_path))
                            .map_err(|e| {
                                PipelineError::Definition(format!("{ctx}: schema unreadable: {e}"))
                            })?;
                        let schema: serde_json::Value = serde_json::from_str(&schema_text)
                            .map_err(|e| {
                                PipelineError::Definition(format!("{ctx}: schema is not JSON: {e}"))
                            })?;
                        // Compiling the schema is the validity check.
                        let _ = jsonschema::Validator::new(&schema).map_err(|e| {
                            PipelineError::Definition(format!("{ctx}: schema is not valid: {e}"))
                        })?;
                        schemas.push(Some(schema));
                    }
                    other => {
                        return Err(PipelineError::Definition(format!(
                            "{ctx}: unknown kind '{other}'"
                        )))
                    }
                }
            }
            stages.push(RuntimeStage {
                id: stage.id.clone(),
                prompt,
                produces: stage.produces.clone(),
                schemas,
            });
        }
        chains.push(RuntimeChain {
            id: chain.id.clone(),
            workdir: chain.workdir.clone(),
            param,
            final_artifact: chain.final_artifact.clone(),
            freshness,
            instances: chain.instances.clone(),
            requires_all: chain.requires_all.clone(),
            stages,
        });
    }
    Ok(RuntimePipeline {
        name: def.name.clone(),
        chains,
    })
}

// ---------------------------------------------------------------------------
// The runner
// ---------------------------------------------------------------------------

/// The machinery: loads pipeline definitions and runs cycles over them.
#[derive(Debug, Clone)]
pub struct PipelineRunner {
    work_root: PathBuf,
    pipelines_dir: PathBuf,
    stage_timeout: Duration,
}

impl PipelineRunner {
    pub fn new(
        work_root: impl Into<PathBuf>,
        pipelines_dir: impl Into<PathBuf>,
        stage_timeout: Duration,
    ) -> Self {
        Self {
            work_root: work_root.into(),
            pipelines_dir: pipelines_dir.into(),
            stage_timeout,
        }
    }

    fn unix_now() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    }

    /// One cycle: every pipeline, every chain, every due instance. Stage
    /// failures are logged and isolated — they never abort the cycle; the
    /// next cycle retries them via staleness.
    pub fn run_cycle<B: AgentBackend>(
        &self,
        backend: &B,
        db: &Connection,
        log: &mut dyn FnMut(&str),
    ) -> Result<(), PipelineError> {
        fs::create_dir_all(&self.work_root)?;
        fs::create_dir_all(self.work_root.join("agent-logs"))?;
        let pipelines = load_pipelines(&self.pipelines_dir)?;
        if pipelines.is_empty() {
            log(&format!(
                "no pipeline definitions in {} — nothing to do",
                self.pipelines_dir.display()
            ));
            return Ok(());
        }
        for pipeline in &pipelines {
            self.run_pipeline(backend, db, log, pipeline);
        }
        Ok(())
    }

    fn run_pipeline<B: AgentBackend>(
        &self,
        backend: &B,
        db: &Connection,
        log: &mut dyn FnMut(&str),
        pipeline: &RuntimePipeline,
    ) {
        // Instance lists, resolved once per cycle.
        let mut instances_by_chain: HashMap<String, Vec<String>> = HashMap::new();
        for chain in &pipeline.chains {
            match self.chain_instances(chain, db, pipeline, log) {
                Ok(instances) => {
                    instances_by_chain.insert(chain.id.clone(), instances);
                }
                Err(e) => {
                    log(&format!(
                        "{}/{}: cannot resolve instances — {e}; skipping chain",
                        pipeline.name, chain.id
                    ));
                }
            }
        }

        for chain in &pipeline.chains {
            let Some(instances) = instances_by_chain.get(&chain.id) else {
                continue; // chain was skipped above
            };
            let instances: Vec<String> = if chain.param.is_none() {
                vec!["".to_string()]
            } else {
                instances.clone()
            };

            // Gating: every required chain must be fresh for every instance.
            let mut stale = Vec::new();
            for req_id in &chain.requires_all {
                let Some(req_chain) = pipeline.chains.iter().find(|c| c.id == *req_id) else {
                    continue; // validated at load
                };
                let Some(req_instances) = instances_by_chain.get(req_id) else {
                    continue;
                };
                let req_instances: Vec<String> = if req_chain.param.is_none() {
                    vec!["".to_string()]
                } else {
                    req_instances.clone()
                };
                for inst in &req_instances {
                    if !self.is_fresh(&self.instance_final(req_chain, inst), req_chain.freshness) {
                        stale.push(format!("{req_id}/{}", display_inst(inst)));
                    }
                }
            }
            if !stale.is_empty() {
                log(&format!(
                    "{}/{}: gated — not running while stale: {}",
                    pipeline.name,
                    chain.id,
                    stale.join(", ")
                ));
                continue;
            }

            for instance in &instances {
                let label = format!(
                    "{}/{}{}",
                    pipeline.name,
                    chain.id,
                    instance_label(chain.param.as_deref(), instance)
                );
                let workdir =
                    self.work_root
                        .join(render(&chain.workdir, chain.param.as_deref(), instance));
                let final_path = workdir.join(&chain.final_artifact);
                if self.is_fresh(&final_path, chain.freshness) {
                    log(&format!("{label}: fresh — skipping"));
                    continue;
                }
                let mut failed = false;
                for stage in &chain.stages {
                    let prompt = render(&stage.prompt, chain.param.as_deref(), instance);
                    match self.run_stage(backend, log, &label, stage, &workdir, &prompt) {
                        Ok(()) => {}
                        Err(e) => {
                            log(&format!(
                                "{label}/{}: FAILED — {e}; will retry next cycle",
                                stage.id
                            ));
                            failed = true;
                            break;
                        }
                    }
                }
                if !failed && self.is_fresh(&final_path, chain.freshness) {
                    log(&format!("{label}: done"));
                }
            }
        }
    }

    /// Resolve a chain's instances: an explicit list, or the symbols fire
    /// holds (from the `securities` table), or nothing for plain chains.
    fn chain_instances(
        &self,
        chain: &RuntimeChain,
        db: &Connection,
        pipeline: &RuntimePipeline,
        log: &mut dyn FnMut(&str),
    ) -> Result<Vec<String>, PipelineError> {
        if chain.param.is_none() {
            return Ok(Vec::new());
        }
        if let Some(list) = &chain.instances {
            return Ok(list.clone());
        }
        // instances_from: "securities"
        let mut stmt = db.prepare("SELECT DISTINCT symbol FROM securities ORDER BY symbol")?;
        let symbols = stmt
            .query_map([], |row| row.get::<_, String>(0))?
            .collect::<Result<Vec<String>, _>>()?;
        // Symbols come from the broker: data, not trust. Anything that cannot
        // be a path component is skipped loudly, never silently.
        let mut safe_symbols = Vec::new();
        for symbol in symbols {
            if safe_single(&symbol) {
                safe_symbols.push(symbol);
            } else {
                log(&format!(
                    "{}/{}: skipping unsafe symbol '{symbol}'",
                    pipeline.name, chain.id
                ));
            }
        }
        if safe_symbols.is_empty() {
            log(&format!(
                "{}/{}: instances_from=securities but the securities table is empty — nothing to run",
                pipeline.name, chain.id
            ));
        }
        Ok(safe_symbols)
    }

    fn run_stage<B: AgentBackend>(
        &self,
        backend: &B,
        log: &mut dyn FnMut(&str),
        label: &str,
        stage: &RuntimeStage,
        workdir: &Path,
        prompt: &str,
    ) -> Result<(), String> {
        fs::create_dir_all(workdir).map_err(|e| e.to_string())?;
        log(&format!(
            "{label}/{}: starting (stage timeout {:?})",
            stage.id, self.stage_timeout
        ));

        let started = std::time::Instant::now();
        let transcript = backend
            .run_session(prompt, workdir, self.stage_timeout)
            .map_err(|e| e.to_string())?;
        let elapsed = started.elapsed();

        // The transcript is the session's audit record; keep it beside the
        // artifacts, out of the way.
        let log_name = format!(
            "{}-{}-{}.log",
            label.replace('/', "-"),
            stage.id,
            Self::unix_now()
        );
        if let Err(e) = fs::write(
            self.work_root.join("agent-logs").join(&log_name),
            transcript,
        ) {
            log(&format!(
                "{label}/{}: transcript could not be saved: {e}",
                stage.id
            ));
        }

        // Validate what the stage claims to have produced. An artifact that
        // fails validation is deleted so staleness — not a separate flag —
        // marks the chain due again next cycle.
        let mut problems = Vec::new();
        for (artifact, schema) in stage.produces.iter().zip(stage.schemas.iter()) {
            let path = workdir.join(&artifact.name);
            if let Err(why) = validate_artifact(&path, &artifact.kind, schema.as_ref()) {
                let _ = fs::remove_file(&path);
                problems.push(format!("{}: {why} (removed)", artifact.name));
            }
        }
        if !problems.is_empty() {
            return Err(format!(
                "artifacts invalid after {elapsed:?}: {}",
                problems.join("; ")
            ));
        }
        Ok(())
    }

    /// The chain instance's final-artifact path.
    fn instance_final(&self, chain: &RuntimeChain, instance: &str) -> PathBuf {
        self.work_root
            .join(render(&chain.workdir, chain.param.as_deref(), instance))
            .join(&chain.final_artifact)
    }

    fn is_fresh(&self, path: &Path, freshness: Duration) -> bool {
        let Ok(modified) = fs::metadata(path).and_then(|m| m.modified()) else {
            return false;
        };
        let Ok(age) = modified.elapsed() else {
            // Clock skew (mtime in the future): treat as fresh rather than
            // re-running forever.
            return true;
        };
        age < freshness
    }
}

/// The per-instance label suffix: `[9999]` for parameterized chains, nothing
/// for plain ones.
fn instance_label(param: Option<&str>, instance: &str) -> String {
    match param {
        Some(_) => format!("[{instance}]"),
        None => String::new(),
    }
}

fn display_inst(instance: &str) -> String {
    if instance.is_empty() {
        "chain".to_string()
    } else {
        instance.to_string()
    }
}

/// One produced artifact, checked against what the definition promised.
fn validate_artifact(
    path: &Path,
    kind: &str,
    schema: Option<&serde_json::Value>,
) -> Result<(), String> {
    let bytes = fs::read(path).map_err(|e| format!("not written ({e})"))?;
    match kind {
        "markdown" => {
            if bytes.is_empty() {
                return Err("empty".into());
            }
            Ok(())
        }
        "json" => {
            let value: serde_json::Value =
                serde_json::from_slice(&bytes).map_err(|e| format!("not valid JSON: {e}"))?;
            let Some(schema) = schema else {
                return Err("json artifact without a schema (validated at load)".into());
            };
            jsonschema::validate(schema, &value).map_err(|e| format!("schema violation: {e}"))
        }
        other => Err(format!("unknown kind '{other}' (validated at load)")),
    }
}

// ---------------------------------------------------------------------------
// The job
// ---------------------------------------------------------------------------

/// Build the `pipeline_cycle` job: hourly, requiring a reasonably fresh
/// `securities` table (for `instances_from: "securities"`), and bounded at
/// twelve hours because a full cycle is many agent sessions.
///
/// Definitions are re-read every cycle, so prompts and schemas can be tweaked
/// without restarting fire.
pub fn cycle_job(
    work_root: String,
    pipelines_dir: String,
    db_path: String,
    agent_binary: String,
    stage_timeout: Duration,
) -> Job {
    Job {
        name: "pipeline_cycle",
        interval: CYCLE_INTERVAL,
        requires: vec![Requirement {
            name: "securities_sync",
            max_age: Duration::from_secs(60 * 60),
        }],
        timeout: Some(CYCLE_TIMEOUT),
        body: Arc::new(move || {
            let (wr, pd, dbp, agent) = (
                work_root.clone(),
                pipelines_dir.clone(),
                db_path.clone(),
                agent_binary.clone(),
            );
            Box::pin(async move {
                tokio::task::spawn_blocking(move || {
                    let work_root = PathBuf::from(wr);
                    let runner =
                        PipelineRunner::new(work_root.clone(), PathBuf::from(pd), stage_timeout);
                    fs::create_dir_all(&work_root)?;
                    let log_file = fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(work_root.join("run.log"))?;
                    let backend = PiBackend::new(agent);
                    let conn = Connection::open_with_flags(&dbp, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
                    let mut file = log_file;
                    let mut log = |line: &str| {
                        let _ = writeln!(file, "[{}] {line}", PipelineRunner::unix_now());
                    };
                    runner.run_cycle(&backend, &conn, &mut log)
                })
                .await
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> {
                    format!("pipeline_cycle worker: {e}").into()
                })?
                .map_err(|e| -> Box<dyn std::error::Error + Send + Sync> { e.into() })
            })
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent::AgentError;
    use std::sync::Mutex;

    /// A fake agent: records what it was asked, sleeps, optionally fails, and
    /// writes scripted files into the workdir.
    struct MockAgent {
        sessions: Mutex<Vec<(String, PathBuf)>>,
        writes: Vec<(String, String)>,
        fail_for: Mutex<Option<String>>,
        delay: Duration,
    }

    impl MockAgent {
        fn new(writes: Vec<(&str, &str)>) -> Self {
            Self {
                sessions: Mutex::new(Vec::new()),
                writes: writes
                    .into_iter()
                    .map(|(a, b)| (a.into(), b.into()))
                    .collect(),
                fail_for: Mutex::new(None),
                delay: Duration::ZERO,
            }
        }
        fn set_fail_for(&self, marker: &str) {
            *self.fail_for.lock().unwrap() = Some(marker.to_string());
        }
        fn clear_fail_for(&self) {
            *self.fail_for.lock().unwrap() = None;
        }
        fn session_count(&self) -> usize {
            self.sessions.lock().unwrap().len()
        }
        fn sessions(&self) -> Vec<(String, PathBuf)> {
            self.sessions.lock().unwrap().clone()
        }
    }

    impl AgentBackend for MockAgent {
        fn run_session(
            &self,
            prompt: &str,
            workdir: &Path,
            timeout: Duration,
        ) -> Result<String, AgentError> {
            if self.delay > timeout {
                std::thread::sleep(timeout);
                return Err(AgentError::TimedOut);
            }
            if self.delay > Duration::ZERO {
                std::thread::sleep(self.delay);
            }
            self.sessions
                .lock()
                .unwrap()
                .push((prompt.to_string(), workdir.to_path_buf()));
            let fail_for = self.fail_for.lock().unwrap().clone();
            if let Some(marker) = fail_for {
                if workdir.to_string_lossy().contains(&marker) {
                    return Err(AgentError::ExitedNonZero(1));
                }
            }
            for (name, contents) in &self.writes {
                fs::write(workdir.join(name), contents)
                    .map_err(|e| AgentError::Io(e.to_string()))?;
            }
            Ok("mock transcript".into())
        }
    }

    /// A throwaway sandbox: `pipelines/` for definitions, `work/` for the
    /// workspace root.
    fn sandbox(name: &str) -> PathBuf {
        let root =
            std::env::temp_dir().join(format!("fire-pipeline-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("pipelines")).unwrap();
        fs::create_dir_all(root.join("work")).unwrap();
        root
    }

    fn write_def(root: &Path, file: &str, json: &str) {
        fs::write(root.join("pipelines").join(file), json).unwrap();
    }

    fn write_prompt(root: &Path, rel: &str, text: &str) {
        let path = root.join("pipelines").join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
    }

    fn runner(root: &Path) -> PipelineRunner {
        PipelineRunner::new(
            root.join("work"),
            root.join("pipelines"),
            Duration::from_secs(5),
        )
    }

    fn run(root: &Path, agent: &MockAgent) -> (Vec<String>, Result<(), PipelineError>) {
        let mut lines = Vec::new();
        let mut log = |line: &str| lines.push(line.to_string());
        let db = Connection::open_in_memory().unwrap();
        let result = runner(root).run_cycle(agent, &db, &mut log);
        (lines, result)
    }

    /// One due parameterized chain: the stage runs, the artifact validates,
    /// and the next cycle skips it as fresh.
    #[test]
    fn cycle_runs_stages_and_skips_when_fresh() {
        let root = sandbox("run-skip");
        write_prompt(&root, "p.md", "Summarize {{symbol}}");
        write_def(
            &root,
            "t.json",
            r#"{
                "name": "t",
                "chains": [{
                    "id": "sec",
                    "workdir": "securities/{{symbol}}",
                    "final_artifact": "out.md",
                    "freshness": "1h",
                    "instances": ["AAA"],
                    "stages": [{
                        "id": "s1",
                        "prompt": "p.md",
                        "produces": [{"name": "out.md", "kind": "markdown"}]
                    }]
                }]
            }"#,
        );
        let agent = MockAgent::new(vec![("out.md", "data")]);

        let (lines, result) = run(&root, &agent);
        assert!(result.is_ok(), "{result:?}");
        assert!(
            agent.session_count() == 1,
            "exactly one session: {:?}",
            lines
        );
        assert!(root.join("work/securities/AAA/out.md").is_file());
        let (prompt, workdir) = &agent.sessions()[0];
        assert_eq!(prompt, "Summarize AAA");
        assert!(workdir.ends_with("securities/AAA"));
        assert!(
            root.join("work/agent-logs").read_dir().unwrap().count() == 1,
            "transcript saved"
        );

        // Second cycle: fresh, no new session.
        let (lines, result) = run(&root, &agent);
        assert!(result.is_ok(), "{result:?}");
        assert!(agent.session_count() == 1, "still one session: {:?}", lines);
        assert!(lines.iter().any(|l| l.contains("fresh — skipping")));
        let _ = fs::remove_dir_all(&root);
    }

    /// An aged final artifact makes the chain due again.
    #[test]
    fn stale_final_artifact_runs_again() {
        let root = sandbox("stale");
        write_prompt(&root, "p.md", "p");
        write_def(
            &root,
            "t.json",
            r#"{
                "name": "t",
                "chains": [{
                    "id": "sec", "workdir": "sec/{{symbol}}", "final_artifact": "out.md",
                    "freshness": "1h", "instances": ["AAA"],
                    "stages": [{"id": "s1", "prompt": "p.md",
                                "produces": [{"name": "out.md", "kind": "markdown"}]}]
                }]
            }"#,
        );
        let agent = MockAgent::new(vec![("out.md", "data")]);
        let _ = run(&root, &agent);
        assert_eq!(agent.session_count(), 1);

        let path = root.join("work/sec/AAA/out.md");
        fs::File::open(&path)
            .unwrap()
            .set_modified(SystemTime::now() - Duration::from_secs(3600))
            .unwrap();
        let _ = run(&root, &agent);
        assert_eq!(agent.session_count(), 2, "re-ran after aging");
        let _ = fs::remove_dir_all(&root);
    }

    /// A failing instance is isolated; the gated chain waits for all
    /// instances to be fresh; the next cycle retries the failure and then
    /// runs the gated chain.
    #[test]
    fn failure_isolates_and_gates() {
        let root = sandbox("gate");
        write_prompt(&root, "p.md", "p");
        write_def(
            &root,
            "t.json",
            r#"{
                "name": "t",
                "chains": [
                    {
                        "id": "sec", "workdir": "sec/{{symbol}}", "final_artifact": "out.md",
                        "freshness": "1h", "instances": ["AAA", "BBB"],
                        "stages": [{"id": "s1", "prompt": "p.md",
                                    "produces": [{"name": "out.md", "kind": "markdown"}]}]
                    },
                    {
                        "id": "port", "workdir": "portfolio", "final_artifact": "sum.md",
                        "freshness": "1h", "requires_all": ["sec"],
                        "stages": [{"id": "p1", "prompt": "p.md",
                                    "produces": [{"name": "sum.md", "kind": "markdown"}]}]
                    }
                ]
            }"#,
        );
        let agent = MockAgent::new(vec![("out.md", "a"), ("sum.md", "s")]);

        agent.set_fail_for("BBB");
        let (lines, result) = run(&root, &agent);
        assert!(result.is_ok(), "{result:?}");
        assert!(lines
            .iter()
            .any(|l| l.contains("BBB") && l.contains("FAILED")));
        assert!(lines.iter().any(|l| l.contains("gated")));
        assert!(!root.join("work/portfolio/sum.md").exists());
        assert_eq!(agent.session_count(), 2, "AAA + failed BBB only: {lines:?}");

        agent.clear_fail_for();
        let (lines, result) = run(&root, &agent);
        assert!(result.is_ok(), "{result:?}");
        assert!(root.join("work/portfolio/sum.md").is_file());
        assert_eq!(
            agent.session_count(),
            4,
            "AAA skipped, BBB retried, port ran: {lines:?}"
        );
        let _ = fs::remove_dir_all(&root);
    }

    /// JSON artifacts are schema-validated; an invalid artifact is deleted so
    /// the chain is due again next cycle.
    #[test]
    fn json_schema_validation() {
        let root = sandbox("json");
        write_prompt(&root, "p.md", "p");
        fs::create_dir_all(root.join("pipelines/schemas")).unwrap();
        fs::write(
            root.join("pipelines/schemas/s.json"),
            r#"{"type":"object","required":["rating"],"properties":{"rating":{"type":"number"}}}"#,
        )
        .unwrap();
        write_def(
            &root,
            "t.json",
            r#"{
                "name": "t",
                "chains": [{
                    "id": "c", "workdir": "c", "final_artifact": "score.json",
                    "freshness": "1h",
                    "stages": [{"id": "s1", "prompt": "p.md",
                                "produces": [{"name": "score.json", "kind": "json", "schema": "schemas/s.json"}]}]
                }]
            }"#,
        );
        let bad = MockAgent::new(vec![("score.json", r#"{"rating":"not-a-number"}"#)]);
        let (lines, result) = run(&root, &bad);
        assert!(result.is_ok(), "{result:?}");
        assert!(
            lines.iter().any(|l| l.contains("schema violation")),
            "{lines:?}"
        );
        assert!(
            !root.join("work/c/score.json").exists(),
            "invalid artifact removed"
        );

        let good = MockAgent::new(vec![("score.json", r#"{"rating":0.9}"#)]);
        let (_, result) = run(&root, &good);
        assert!(result.is_ok(), "{result:?}");
        assert!(root.join("work/c/score.json").is_file());
        let _ = fs::remove_dir_all(&root);
    }

    /// `instances_from: "securities"` resolves the symbols fire holds, sorted.
    #[test]
    fn instances_from_securities_table() {
        let root = sandbox("fromdb");
        write_prompt(&root, "p.md", "p");
        write_def(
            &root,
            "t.json",
            r#"{
                "name": "t",
                "chains": [{
                    "id": "sec", "workdir": "sec/{{symbol}}", "final_artifact": "out.md",
                    "freshness": "1h", "instances_from": "securities",
                    "stages": [{"id": "s1", "prompt": "p.md",
                                "produces": [{"name": "out.md", "kind": "markdown"}]}]
                }]
            }"#,
        );
        let agent = MockAgent::new(vec![("out.md", "a")]);
        let mut lines = Vec::new();
        let mut log = |line: &str| lines.push(line.to_string());
        let db = Connection::open_in_memory().unwrap();
        db.execute("CREATE TABLE securities (symbol TEXT)", [])
            .unwrap();
        db.execute(
            "INSERT INTO securities (symbol) VALUES ('ZZZ'), ('AAA')",
            [],
        )
        .unwrap();
        runner(&root).run_cycle(&agent, &db, &mut log).unwrap();
        let dirs: Vec<String> = agent
            .sessions()
            .iter()
            .map(|(_, w)| w.file_name().unwrap().to_string_lossy().into_owned())
            .collect();
        assert_eq!(dirs, vec!["AAA", "ZZZ"]);
        let _ = fs::remove_dir_all(&root);
    }

    /// A session that outlives the stage timeout is killed and the stage
    /// fails.
    #[test]
    fn timeout_kills_session() {
        let root = sandbox("timeout");
        write_prompt(&root, "p.md", "p");
        write_def(
            &root,
            "t.json",
            r#"{
                "name": "t",
                "chains": [{
                    "id": "c", "workdir": "c", "final_artifact": "out.md", "freshness": "1h",
                    "stages": [{"id": "s1", "prompt": "p.md",
                                "produces": [{"name": "out.md", "kind": "markdown"}]}]
                }]
            }"#,
        );
        let mut agent = MockAgent::new(vec![("out.md", "a")]);
        agent.delay = Duration::from_millis(500);
        let mut lines = Vec::new();
        let mut log = |line: &str| lines.push(line.to_string());
        let db = Connection::open_in_memory().unwrap();
        // 100ms stage timeout, 500ms session.
        PipelineRunner::new(
            root.join("work"),
            root.join("pipelines"),
            Duration::from_millis(100),
        )
        .run_cycle(&agent, &db, &mut log)
        .unwrap();
        assert!(lines.iter().any(|l| l.contains("timed out")), "{lines:?}");
        let _ = fs::remove_dir_all(&root);
    }

    /// An empty pipelines directory is a valid state: the cycle is a no-op.
    #[test]
    fn empty_pipelines_dir_is_fine() {
        let root = sandbox("empty");
        let (lines, result) = run(&root, &MockAgent::new(vec![]));
        assert!(result.is_ok(), "{result:?}");
        assert!(lines.iter().any(|l| l.contains("nothing to do")));
        let _ = fs::remove_dir_all(&root);
    }

    /// Definition problems are rejected at load time, with the file named.
    #[test]
    fn load_rejects_bad_definitions() {
        let root = sandbox("baddefs");
        write_prompt(&root, "p.md", "hello");
        write_prompt(&root, "px.md", "hi {{x}}");

        let expect_error = |def: &str| {
            write_def(&root, "bad.json", def);
            let (lines, result) = run(&root, &MockAgent::new(vec![]));
            match result {
                Err(PipelineError::Definition(msg)) => {
                    assert!(msg.contains("bad.json"), "file named: {msg}");
                }
                other => panic!("expected Definition error: {other:?} lines: {lines:?}"),
            }
        };

        // requires_all points at a chain declared later.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "b", "workdir": "b", "final_artifact": "x.md", "freshness": "1h",
                  "stages": [], "requires_all": ["a"] },
                { "id": "a", "workdir": "a", "final_artifact": "x.md", "freshness": "1h", "stages": [] } ] }"#,
        );
        // unsafe workdir (traversal).
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "../etc", "final_artifact": "x.md", "freshness": "1h", "stages": [] } ] }"#,
        );
        // json artifact without a schema.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c", "final_artifact": "x.json", "freshness": "1h",
                  "stages": [{ "id": "s", "prompt": "p.md", "produces": [{ "name": "x.json", "kind": "json" }] }] } ] }"#,
        );
        // missing prompt file.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c", "final_artifact": "x.md", "freshness": "1h",
                  "stages": [{ "id": "s", "prompt": "nope.md", "produces": [] }] } ] }"#,
        );
        // both instances and instances_from.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c/{{x}}", "final_artifact": "x.md", "freshness": "1h",
                  "instances": ["A"], "instances_from": "securities", "stages": [] } ] }"#,
        );
        // unknown instances_from.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c/{{x}}", "final_artifact": "x.md", "freshness": "1h",
                  "instances_from": "foo", "stages": [] } ] }"#,
        );
        // parameterized workdir, no instance source.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c/{{x}}", "final_artifact": "x.md", "freshness": "1h", "stages": [] } ] }"#,
        );
        // bad freshness.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c", "final_artifact": "x.md", "freshness": "xyz", "stages": [] } ] }"#,
        );
        // two different parameters in one workdir.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "a/{{x}}-b/{{y}}", "final_artifact": "x.md", "freshness": "1h",
                  "instances": ["A"], "stages": [] } ] }"#,
        );
        // prompt uses a parameter the chain does not have.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c", "final_artifact": "x.md", "freshness": "1h",
                  "stages": [{ "id": "s", "prompt": "px.md", "produces": [] }] } ] }"#,
        );
        // unsafe instance value.
        expect_error(
            r#"{ "name": "t", "chains": [
                { "id": "c", "workdir": "c/{{x}}", "final_artifact": "x.md", "freshness": "1h",
                  "instances": ["a/b"], "stages": [] } ] }"#,
        );
        let _ = fs::remove_dir_all(&root);
    }
}

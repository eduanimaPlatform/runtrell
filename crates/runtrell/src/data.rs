// SPDX-License-Identifier: Apache-2.0
//! Owned data, validation evidence, and context. No model supplied authority.
use crate::preparation::{MemoryReservation, PreparedBytes};
use crate::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
mod body;
pub use body::{BodySource, ExternalBody, MemoryBodySource};
mod local;
use local::Local;

pub fn content_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(bytes))
}
pub(crate) fn binary_text(text: &str) -> bool {
    text.chars()
        .any(|c| c.is_control() && !['\r', '\n', '\t'].contains(&c))
}
fn invalid(code: &str) -> Error {
    Error::Invalid(code.into())
}
/// Portable ASCII paths; case aliases are rejected when building a manifest.
pub const MAX_LOGICAL_PATH_BYTES: usize = 1024;
pub const MAX_PATH_COMPONENT_BYTES: usize = 128;
pub const MAX_SEARCH_QUERY_BYTES: usize = 4096;
pub const MIN_SEARCH_BYTES: usize = 128;

pub fn logical_path(path: &str) -> Result<()> {
    if path.len() > MAX_LOGICAL_PATH_BYTES
        || path.split('/').any(|p| {
            p.is_empty()
                || p == "."
                || p == ".."
                || p.len() > MAX_PATH_COMPONENT_BYTES
                || !p
                    .bytes()
                    .all(|b| b.is_ascii_alphabetic() || b.is_ascii_digit() || b"._-".contains(&b))
        })
    {
        return Err(invalid("PATH_NOT_CANONICAL"));
    }
    Ok(())
}
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct Namespace {
    pub owner: RunHandle,
    pub agent: String,
}
impl Namespace {
    fn key(&self) -> Result<String> {
        for s in [&self.owner.tenant, &self.owner.id, &self.agent] {
            logical_path(s)?;
            if s.contains('/') {
                return Err(invalid("IDENTITY"));
            }
        }
        Ok(digest(&json!(self)))
    }
}
fn run_key(run: &RunHandle) -> String {
    // The control store accepts opaque tenant/run IDs. Hashing makes them safe
    // physical keys; erasure must also fence runs with no data namespaces.
    digest(&json!(run))
}
/// Constructed by a trusted host from the authenticated Run and Agent, never tool arguments.
#[derive(Clone, Debug)]
pub struct Access {
    actor: Namespace,
    target: Namespace,
    grant: Option<String>,
}
impl Access {
    pub fn owner(ns: Namespace) -> Self {
        Self {
            actor: ns.clone(),
            target: ns,
            grant: None,
        }
    }
    pub fn for_actor(actor: Namespace, target: Namespace) -> Self {
        Self {
            actor,
            target,
            grant: None,
        }
    }
    pub fn actor(&self) -> &Namespace {
        &self.actor
    }
    pub fn namespace(&self) -> &Namespace {
        &self.target
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileVersion {
    pub path: String,
    pub revision: u64,
    pub hash: String,
    pub bytes: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media_type: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkspaceSnapshot {
    pub namespace: Namespace,
    pub revision: u64,
    pub files: Vec<FileVersion>,
    pub hash: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Change {
    Write {
        path: String,
        expected: Option<u64>,
        bytes: Vec<u8>,
    },
    LinkExternal {
        path: String,
        expected: Option<u64>,
        body: ExternalBody,
    },
    Delete {
        path: String,
        expected: u64,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExactEdit {
    pub path: String,
    pub expected_digest: String,
    pub old_text: String,
    pub new_text: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Page<T> {
    pub entries: Vec<T>,
    pub next: Option<String>,
    pub truncated: bool,
}
/// A bounded read whose bytes remain admitted while any clone is held.
#[derive(Clone, Serialize, Deserialize)]
pub struct ByteRange {
    bytes: Arc<Vec<u8>>,
    pub offset: u64,
    pub total: u64,
    pub truncated: bool,
    #[serde(skip)]
    reservation: Option<preparation::MemoryReservation>,
}

impl ByteRange {
    /// Construct a range from bytes covered by the supplied reservation.
    pub fn new(
        bytes: Vec<u8>,
        offset: u64,
        total: u64,
        reservation: preparation::MemoryReservation,
    ) -> Self {
        let truncated = offset.saturating_add(bytes.len() as u64) < total;
        Self {
            bytes: Arc::new(bytes),
            offset,
            total,
            truncated,
            reservation: Some(reservation),
        }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The live reservation. A deserialized range has no reservation.
    pub fn reservation(&self) -> Option<&preparation::MemoryReservation> {
        self.reservation.as_ref()
    }
}

impl std::fmt::Debug for ByteRange {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ByteRange")
            .field("bytes", &self.bytes)
            .field("offset", &self.offset)
            .field("total", &self.total)
            .field("truncated", &self.truncated)
            .finish()
    }
}

impl PartialEq for ByteRange {
    fn eq(&self, other: &Self) -> bool {
        self.bytes == other.bytes
            && self.offset == other.offset
            && self.total == other.total
            && self.truncated == other.truncated
    }
}

impl Eq for ByteRange {}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Match {
    pub path: String,
    pub line: usize,
    pub text: String,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum DataClass {
    Workspace,
    Intermediate,
    Final,
    Checkpoint,
    Log,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClassPolicy {
    pub max_bytes: usize,
    /// Retention period in milliseconds (default 86_400_000 = 1 day), added to the
    /// host Clock `now` (Unix milliseconds) with saturating arithmetic.
    pub retention: u64,
    pub deletable: bool,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoragePolicy {
    pub classes: BTreeMap<DataClass, ClassPolicy>,
    pub max_read: usize,
    pub max_entries: usize,
    pub max_edits: usize,
    pub max_edit_bytes: usize,
}
impl Default for StoragePolicy {
    fn default() -> Self {
        Self {
            classes: [
                DataClass::Workspace,
                DataClass::Intermediate,
                DataClass::Final,
                DataClass::Checkpoint,
                DataClass::Log,
            ]
            .into_iter()
            .map(|c| {
                (
                    c,
                    ClassPolicy {
                        max_bytes: 16 * 1024 * 1024,
                        retention: 86_400_000,
                        deletable: true,
                    },
                )
            })
            .collect(),
            max_read: 256 * 1024,
            max_entries: 1000,
            max_edits: 64,
            max_edit_bytes: 1024 * 1024,
        }
    }
}
/// Host-selected identity and immutable metadata within one owned namespace.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactSpec {
    pub id: String,
    pub media_type: String,
    pub class: DataClass,
}
/// Persisted staging token, not authority. Stores must compare it with owned state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Staged {
    pub id: String,
    pub owner: Namespace,
    pub body: StoredBody,
    pub class: DataClass,
    pub media_type: String,
    /// Unix milliseconds: `now + retention` of the staging class.
    pub expires_at: u64,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ArtifactRef {
    pub owner: Namespace,
    pub id: String,
    pub revision: u64,
    pub hash: String,
    pub bytes: u64,
    pub manifest: Vec<FileVersion>,
    /// Unix milliseconds. Deletion is allowed only at or after this time; a
    /// Final-completed artifact also needs the Final class retention added.
    pub retention_until: u64,
    pub class: DataClass,
    pub media_type: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Blob {
    reference: ArtifactRef,
    body: StoredBody,
    completion: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct File {
    version: FileVersion,
    body: StoredBody,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum StoredBody {
    Inline(Vec<u8>),
    External(ExternalBody),
}
impl StoredBody {
    fn length(&self) -> u64 {
        match self {
            Self::Inline(bytes) => bytes.len() as u64,
            Self::External(body) => body.bytes,
        }
    }

    fn content_hash(&self) -> String {
        match self {
            Self::Inline(bytes) => content_digest(bytes),
            Self::External(body) => body.hash.clone(),
        }
    }

    fn inline_len(&self) -> usize {
        match self {
            Self::Inline(bytes) => bytes.len(),
            Self::External(_) => 0,
        }
    }
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct Grant {
    actor: Namespace,
    revision: u64,
    artifact_revision: u64,
    context_revision: u64,
    write: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidatorKey {
    pub name: String,
    pub version: String,
}
impl ValidatorKey {
    pub fn new(name: &str, version: &str) -> Self {
        Self {
            name: name.into(),
            version: version.into(),
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Target {
    pub snapshot: Option<WorkspaceSnapshot>,
    pub artifacts: Vec<ArtifactRef>,
    pub value: Value,
    pub basis_revision: u64,
    pub config_version: String,
}
impl Target {
    pub fn structured(value: Value, basis_revision: u64, config: &str) -> Self {
        Self {
            snapshot: None,
            artifacts: vec![],
            value,
            basis_revision,
            config_version: config.into(),
        }
    }
    pub fn artifact(
        snapshot: WorkspaceSnapshot,
        value: Value,
        basis_revision: u64,
        config: &str,
    ) -> Self {
        Self {
            snapshot: Some(snapshot),
            artifacts: vec![],
            value,
            basis_revision,
            config_version: config.into(),
        }
    }
    pub fn with_artifact(mut self, artifact: ArtifactRef) -> Self {
        self.artifacts.push(artifact);
        self
    }
    pub fn hash(&self) -> String {
        digest(&json!(self))
    }
    pub fn output(&self) -> Value {
        self.value.clone()
    }
}
/// Only host registered implementations can issue evidence; no workspace executables loaded.
pub trait TargetValidator: Send + Sync {
    fn key(&self) -> ValidatorKey;
    fn check(&self, target: &Target) -> Result<Vec<Diagnostic>>;
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Evidence {
    pub id: String,
    pub target_hash: String,
    pub receipt: ValidationReceipt,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Source {
    System,
    Configuration,
    Input,
    Document,
    Tool,
    Summary,
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ContextItem {
    pub source: Source,
    pub value: Value,
}
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ContextState {
    pub revision: u64,
    pub high_water: u64,
    pub purpose: String,
    pub constraints: Vec<String>,
    pub unfinished: Vec<String>,
    pub artifacts: Vec<ArtifactRef>,
    pub facts: Vec<ContextItem>,
    pub history: Vec<ContextItem>,
    pub summary: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
struct State {
    schema: u32,
    staged: BTreeMap<String, Staged>,
    revision: u64,
    artifact_revision: u64,
    files: BTreeMap<String, File>,
    grants: BTreeMap<String, Grant>,
    blobs: BTreeMap<String, Blob>,
    evidence: BTreeMap<String, Evidence>,
    completions: BTreeMap<String, String>,
    context: ContextState,
    retention: BTreeMap<DataClass, u64>,
}
impl Default for State {
    fn default() -> Self {
        Self {
            schema: 4,
            staged: BTreeMap::new(),
            revision: 0,
            artifact_revision: 0,
            files: BTreeMap::new(),
            grants: BTreeMap::new(),
            blobs: BTreeMap::new(),
            evidence: BTreeMap::new(),
            completions: BTreeMap::new(),
            context: ContextState::default(),
            retention: BTreeMap::new(),
        }
    }
}

/// The complete recoverable payload for a Run. A tombstone contains no namespace
/// state and prevents subsequent writes from recreating one.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct RunData {
    schema: u32,
    erased: bool,
    namespaces: BTreeMap<String, State>,
}
impl Default for RunData {
    fn default() -> Self {
        Self {
            schema: 1,
            erased: false,
            namespaces: BTreeMap::new(),
        }
    }
}

#[derive(Clone)]
enum Backend {
    Memory(Arc<Mutex<BTreeMap<String, Arc<Mutex<RunData>>>>>),
    Local(Arc<Local>),
    External(Arc<dyn NamespaceBackend>),
}
#[derive(Clone)]
pub struct DataStore {
    backend: Backend,
    policy: StoragePolicy,
    body_source: Option<Arc<dyn BodySource>>,
    verified_bodies: Arc<Mutex<body::VerifiedBodies>>,
    preparation_budget: Option<preparation::MemoryBudget>,
    inline_body_limit: usize,
}
/// Opaque, versioned Run state. Adapters must durably CAS the complete
/// payload; no partial state may become visible. Version tokens must prevent ABA.
pub trait NamespaceBackend: Send + Sync {
    fn load(&self, namespace: &str) -> Result<(String, Option<Vec<u8>>)>;
    fn compare_exchange(&self, namespace: &str, expected: &str, payload: &[u8]) -> Result<()>;
}
impl DataStore {
    pub fn external(backend: Arc<dyn NamespaceBackend>, policy: StoragePolicy) -> Self {
        Self {
            backend: Backend::External(backend),
            policy,
            body_source: None,
            verified_bodies: Arc::default(),
            preparation_budget: None,
            inline_body_limit: usize::MAX,
        }
    }
    pub fn memory(policy: StoragePolicy) -> Self {
        Self {
            backend: Backend::Memory(Arc::default()),
            policy,
            body_source: None,
            verified_bodies: Arc::default(),
            preparation_budget: None,
            inline_body_limit: usize::MAX,
        }
    }
    pub fn local(root: &std::path::Path, policy: StoragePolicy) -> Result<Self> {
        Ok(Self {
            backend: Backend::Local(Arc::new(Local::open(root)?)),
            policy,
            body_source: None,
            verified_bodies: Arc::default(),
            preparation_budget: None,
            inline_body_limit: usize::MAX,
        })
    }
    /// Share a worker's budget with the tools using this store.
    pub fn with_preparation_budget(mut self, budget: preparation::MemoryBudget) -> Self {
        self.preparation_budget = Some(budget);
        self
    }
    pub fn policy(&self) -> &StoragePolicy {
        &self.policy
    }
    /// Remove every recoverable namespace payload in this Run. Repeating the
    /// operation succeeds; normal data operations thereafter return Closed.
    pub fn erase_run(&self, run: &RunHandle) -> Result<()> {
        let key = run_key(run);
        let erase = |data: &mut RunData| {
            if data.schema != 1 {
                return Err(Error::Unsupported("run data schema".into()));
            }
            data.erased = true;
            data.namespaces.clear();
            Ok(())
        };
        match &self.backend {
            Backend::Memory(map) => {
                let data = map
                    .lock()
                    .map_err(|_| Error::Storage)?
                    .entry(key)
                    .or_default()
                    .clone();
                let mut guard = data.lock().map_err(|_| Error::Storage)?;
                erase(&mut guard)
            }
            Backend::Local(local) => local.tx(&key, erase),
            Backend::External(backend) => {
                let (version, bytes) = backend.load(&key)?;
                let mut data: RunData = match bytes {
                    Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?,
                    None => RunData::default(),
                };
                if data.schema != 1 {
                    return Err(Error::Unsupported("run data schema".into()));
                }
                if data.erased && data.namespaces.is_empty() {
                    return Ok(());
                }
                erase(&mut data)?;
                let payload = serde_json::to_vec(&data).map_err(|_| Error::Storage)?;
                backend.compare_exchange(&key, &version, &payload)
            }
        }
    }
    fn tx<R>(&self, a: &Access, write: bool, f: impl FnOnce(&mut State) -> Result<R>) -> Result<R> {
        self.transaction(a, write, false, f)
    }
    fn transaction<R>(
        &self,
        a: &Access,
        write: bool,
        skip_unchanged: bool,
        f: impl FnOnce(&mut State) -> Result<R>,
    ) -> Result<R> {
        a.actor.key()?;
        let namespace = a.target.key()?;
        let key = run_key(&a.target.owner);
        let apply = |data: &mut RunData| {
            if data.schema != 1 {
                return Err(Error::Unsupported("run data schema".into()));
            }
            if data.erased {
                return Err(Error::Closed);
            }
            let s = data.namespaces.entry(namespace).or_default();
            if s.schema != 4 {
                return Err(Error::Unsupported("data state schema".into()));
            }
            if a.actor != a.target {
                let g = a
                    .grant
                    .as_ref()
                    .and_then(|id| s.grants.get(id))
                    .ok_or(Error::PermissionDenied)?;
                if g.actor != a.actor
                    || g.revision != s.revision
                    || g.artifact_revision != s.artifact_revision
                    || g.context_revision != s.context.revision
                    || (write && !g.write)
                {
                    return Err(Error::PermissionDenied);
                }
            }
            for (path, file) in &s.files {
                logical_path(path)?;
                if file.version.path != *path || file.version.revision > s.revision {
                    return Err(Error::Storage);
                }
                let metadata_matches = match &file.body {
                    StoredBody::Inline(bytes) => {
                        file.version.bytes == bytes.len() as u64
                            && file.version.media_type.is_none()
                    }
                    StoredBody::External(body) => {
                        body.validate().is_ok()
                            && file.version.hash == body.hash
                            && file.version.bytes == body.bytes
                            && file.version.media_type.as_deref() == Some(body.media_type.as_str())
                    }
                };
                if !metadata_matches {
                    return Err(Error::Storage);
                }
            }
            if !write {
                return f(s);
            }
            let mut next = s.clone();
            let out = f(&mut next)?;
            *s = next;
            Ok(out)
        };
        match &self.backend {
            Backend::Memory(map) => {
                let state = map
                    .lock()
                    .map_err(|_| Error::Storage)?
                    .entry(key)
                    .or_default()
                    .clone();
                let mut guard = state.lock().map_err(|_| Error::Storage)?;
                apply(&mut guard)
            }
            Backend::Local(local) => local.tx(&key, apply),
            Backend::External(backend) => {
                let (version, bytes) = backend.load(&key)?;
                let mut state: RunData = match bytes {
                    Some(bytes) => serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?,
                    None => RunData::default(),
                };
                let before = if write && skip_unchanged {
                    Some(serde_json::to_vec(&state).map_err(|_| Error::Storage)?)
                } else {
                    None
                };
                let out = apply(&mut state)?;
                if write {
                    let payload = serde_json::to_vec(&state).map_err(|_| Error::Storage)?;
                    if before.as_ref() != Some(&payload) {
                        backend.compare_exchange(&key, &version, &payload)?;
                    }
                }
                Ok(out)
            }
        }
    }
    fn class(&self, c: DataClass) -> Result<&ClassPolicy> {
        self.policy
            .classes
            .get(&c)
            .ok_or_else(|| invalid("CLASS_POLICY"))
    }
    fn snapshot_of(a: &Access, s: &State) -> WorkspaceSnapshot {
        let files = s
            .files
            .values()
            .map(|f| f.version.clone())
            .collect::<Vec<_>>();
        WorkspaceSnapshot {
            namespace: a.target.clone(),
            revision: s.revision,
            hash: digest(&json!([a.target, s.revision, files])),
            files,
        }
    }
    fn check_target(a: &Access, s: &State, target: &Target) -> Result<()> {
        if let Some(snapshot) = &target.snapshot
            && *snapshot != Self::snapshot_of(a, s)
        {
            return Err(Error::Conflict);
        }
        for r in &target.artifacts {
            let b = s.blobs.get(&r.id).ok_or(Error::NotFound)?;
            if r.owner != a.target || b.reference != *r {
                return Err(Error::Conflict);
            }
        }
        Ok(())
    }
    /// Host verifies the child record from RunStore; identity cannot be supplied by model.
    pub async fn share(
        &self,
        a: &Access,
        child: &RunRecord,
        agent: &str,
        write: bool,
        revision: u64,
    ) -> Result<Access> {
        let this = self.clone();
        let a = a.to_owned();
        let child = child.to_owned();
        let agent = agent.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let child = &child;
            let agent = &agent;
            if a.actor != a.target
                || child.spec.parent.as_ref() != Some(&a.target.owner)
                || child.handle.tenant != a.target.owner.tenant
                || child.spec.tenant != child.handle.tenant
            {
                return Err(Error::PermissionDenied);
            }
            let actor = Namespace {
                owner: child.handle.clone(),
                agent: agent.into(),
            };
            actor.key()?;
            this.tx(a, true, |s| {
                if revision != s.revision {
                    return Err(Error::Conflict);
                }
                let id = uuid::Uuid::new_v4().to_string();
                if s.grants.len() >= this.policy.max_entries {
                    return Err(invalid("GRANT_CAPACITY"));
                }
                s.grants.insert(
                    id.clone(),
                    Grant {
                        actor: actor.clone(),
                        revision,
                        artifact_revision: s.artifact_revision,
                        context_revision: s.context.revision,
                        write,
                    },
                );
                Ok(Access {
                    actor,
                    target: a.target.clone(),
                    grant: Some(id),
                })
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn revoke(&self, a: &Access) -> Result<()> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            if a.actor != a.target {
                return Err(Error::PermissionDenied);
            }
            this.tx(a, true, |s| {
                s.grants.clear();
                Ok(())
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    fn apply(
        &self,
        a: &Access,
        s: &mut State,
        expected: u64,
        changes: Vec<Change>,
    ) -> Result<WorkspaceSnapshot> {
        if s.revision != expected {
            return Err(Error::Conflict);
        }
        if changes.is_empty() || changes.len() > self.policy.max_edits {
            return Err(invalid("EDIT_LIMIT"));
        }
        let revision = s.revision.checked_add(1).ok_or(Error::Conflict)?;
        let mut seen = std::collections::BTreeSet::new();
        let mut input = 0usize;
        for change in changes {
            let path = match &change {
                Change::Write { path, .. }
                | Change::LinkExternal { path, .. }
                | Change::Delete { path, .. } => path,
            };
            logical_path(path)?;
            if !seen.insert(path.clone()) {
                return Err(invalid("DUPLICATE_PATH"));
            }
            match change {
                Change::Write {
                    path,
                    expected,
                    bytes,
                } => {
                    if s.files.get(&path).map(|f| f.version.revision) != expected {
                        return Err(Error::Conflict);
                    }
                    if bytes.len() > self.inline_body_limit {
                        return Err(Error::RequestByteLimit);
                    }
                    input = input
                        .checked_add(bytes.len())
                        .ok_or_else(|| invalid("CAPACITY"))?;
                    let version = FileVersion {
                        path: path.clone(),
                        revision,
                        hash: content_digest(&bytes),
                        bytes: bytes.len() as u64,
                        media_type: None,
                    };
                    s.files.insert(
                        path,
                        File {
                            version,
                            body: StoredBody::Inline(bytes),
                        },
                    );
                }
                Change::LinkExternal {
                    path,
                    expected,
                    body,
                } => {
                    if a.actor != a.target {
                        return Err(Error::PermissionDenied);
                    }
                    if self.body_source.is_none() {
                        return Err(Error::Unsupported("external body source".into()));
                    }
                    body.validate()?;
                    if s.files.get(&path).map(|f| f.version.revision) != expected {
                        return Err(Error::Conflict);
                    }
                    let version = FileVersion {
                        path: path.clone(),
                        revision,
                        hash: body.hash.clone(),
                        bytes: body.bytes,
                        media_type: Some(body.media_type.clone()),
                    };
                    s.files.insert(
                        path,
                        File {
                            version,
                            body: StoredBody::External(body),
                        },
                    );
                }
                Change::Delete { path, expected } => {
                    if s.files.get(&path).map(|f| f.version.revision) != Some(expected) {
                        return Err(Error::Conflict);
                    }
                    s.files.remove(&path);
                }
            }
        }
        let limit = self.class(DataClass::Workspace)?.max_bytes;
        if input > limit || s.files.values().map(|f| f.body.inline_len()).sum::<usize>() > limit {
            return Err(Error::StorageByteLimit);
        }
        if s.files.len() > self.policy.max_entries {
            return Err(invalid("CAPACITY"));
        }
        let mut aliases = BTreeMap::new();
        for path in s.files.keys() {
            let mut prefix = String::new();
            for part in path.split('/') {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                if let Some(previous) = aliases.insert(prefix.to_ascii_lowercase(), prefix.clone())
                    && previous != prefix
                {
                    return Err(invalid("PATH_ALIAS"));
                }
            }
        }
        for path in s.files.keys() {
            let mut prefix = String::new();
            for part in path.split('/').take(path.split('/').count() - 1) {
                if !prefix.is_empty() {
                    prefix.push('/');
                }
                prefix.push_str(part);
                if s.files.contains_key(&prefix) {
                    return Err(invalid("FILE_PARENT"));
                }
            }
        }
        s.revision = revision;
        Ok(Self::snapshot_of(a, s))
    }
    pub async fn commit(
        &self,
        a: &Access,
        expected: u64,
        changes: Vec<Change>,
    ) -> Result<WorkspaceSnapshot> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            this.tx(a, true, |s| this.apply(a, s, expected, changes))
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn exact_replace(
        &self,
        a: &Access,
        expected: u64,
        edits: Vec<ExactEdit>,
    ) -> Result<WorkspaceSnapshot> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            if edits.is_empty() || edits.len() > this.policy.max_edits {
                return Err(invalid("EDIT_LIMIT"));
            }
            this.tx(a, true, |s| {
                if s.revision != expected {
                    return Err(Error::Conflict);
                }
                let mut total = 0usize;
                let mut changes: BTreeMap<String, (u64, Vec<u8>)> = BTreeMap::new();
                for (edit_index, e) in edits.into_iter().enumerate() {
                    logical_path(&e.path)?;
                    total = total
                        .checked_add(e.old_text.len())
                        .and_then(|n| n.checked_add(e.new_text.len()))
                        .ok_or_else(|| invalid("EDIT_LIMIT"))?;
                    if total > this.policy.max_edit_bytes {
                        return Err(invalid("EDIT_LIMIT"));
                    }
                    let file = s.files.get(&e.path).ok_or(Error::NotFound)?;
                    if file.version.hash != e.expected_digest {
                        return Err(Error::Conflict);
                    }
                    let StoredBody::Inline(original) = &file.body else {
                        return Err(Error::Unsupported("edit external body".into()));
                    };
                    if content_digest(original) != file.version.hash {
                        return Err(Error::Storage);
                    }
                    let staged_bytes = changes
                        .get(&e.path)
                        .map(|(_, bytes)| bytes.as_slice())
                        .unwrap_or(original);
                    let text =
                        std::str::from_utf8(staged_bytes).map_err(|_| invalid("NON_UTF8"))?;
                    if binary_text(text) {
                        return Err(invalid("BINARY"));
                    }
                    if binary_text(&e.old_text) || binary_text(&e.new_text) {
                        return Err(invalid("BINARY"));
                    }
                    if e.old_text.is_empty() {
                        return Err(invalid("EMPTY_MATCH"));
                    }
                    // Overlapping occurrences count too, e.g. aa in aaa is ambiguous.
                    let count = text
                        .char_indices()
                        .filter(|(i, _)| text[*i..].starts_with(&e.old_text))
                        .count();
                    if count != 1 {
                        let code = if count == 0 {
                            "NO_MATCH"
                        } else {
                            "MULTIPLE_MATCHES"
                        };
                        return Err(Error::Invalid(format!("{code}:{edit_index}:{count}")));
                    }
                    let bytes = text.replacen(&e.old_text, &e.new_text, 1).into_bytes();
                    changes.insert(e.path, (file.version.revision, bytes));
                }
                this.apply(
                    a,
                    s,
                    expected,
                    changes
                        .into_iter()
                        .map(|(path, (revision, bytes))| Change::Write {
                            path,
                            expected: Some(revision),
                            bytes,
                        })
                        .collect(),
                )
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub fn stage(&self, a: &Access, bytes: &[u8], class: DataClass, now: u64) -> Result<Staged> {
        self.stage_raw(
            a,
            ArtifactSpec {
                id: uuid::Uuid::new_v4().to_string(),
                media_type: "application/octet-stream".into(),
                class,
            },
            bytes,
            now,
        )
    }
    /// Stage raw bytes under a host-selected, namespace-scoped stable ID.
    /// Identical retries preserve metadata and expiry; conflicting content is rejected.
    pub fn stage_named(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: &[u8],
        now: u64,
    ) -> Result<Staged> {
        if a.actor != a.target {
            return Err(Error::PermissionDenied);
        }
        self.stage_raw(a, spec, bytes, now)
    }
    fn stage_raw(&self, a: &Access, spec: ArtifactSpec, bytes: &[u8], now: u64) -> Result<Staged> {
        if spec.id.is_empty()
            || spec.id.len() > 1024
            || spec.id.chars().any(char::is_control)
            || spec.media_type.is_empty()
            || spec.media_type.len() > 1024
            || spec.media_type.chars().any(char::is_control)
        {
            return Err(invalid("ARTIFACT_METADATA"));
        }
        let class = spec.class;
        if bytes.len() > self.class(class)?.max_bytes {
            return self.tx(a, false, |state| {
                Err(
                    if state.staged.contains_key(&spec.id) || state.blobs.contains_key(&spec.id) {
                        Error::Conflict
                    } else {
                        Error::StorageByteLimit
                    },
                )
            });
        }
        // Authorize before invoking the object store. The write transaction
        // rechecks the namespace and grant before publishing the token.
        if class != DataClass::Checkpoint && bytes.len() > self.inline_body_limit {
            self.transaction(a, true, true, |_| Ok(()))?;
        }
        let body = self.stage_body(a, &spec, bytes)?;
        let ArtifactSpec { id, media_type, .. } = spec;
        let mut staged = Staged {
            id,
            owner: a.target.clone(),
            body,
            class,
            media_type,
            expires_at: 0,
        };
        self.transaction(a, true, true, |s| {
            if let Some(blob) = s.blobs.get(&staged.id) {
                if blob.body != staged.body
                    || blob.reference.class != class
                    || blob.reference.media_type != staged.media_type
                {
                    return Err(Error::Conflict);
                }
                // Saved retries use the committed retention boundary, never retry time.
                return Ok(Staged {
                    expires_at: blob.reference.retention_until,
                    ..staged
                });
            }
            if let Some(previous) = s.staged.get(&staged.id) {
                if previous.body != staged.body
                    || previous.class != class
                    || previous.media_type != staged.media_type
                {
                    return Err(Error::Conflict);
                }
                return Ok(previous.clone());
            }
            let policy = self.class(class)?;
            staged.expires_at = now.saturating_add(policy.retention);
            if s.staged
                .values()
                .filter(|v| v.class == class)
                .map(|v| v.body.inline_len())
                .sum::<usize>()
                .saturating_add(staged.body.inline_len())
                > self.class(class)?.max_bytes
            {
                return Err(Error::StorageByteLimit);
            }
            if s.staged.len() >= self.policy.max_entries {
                return Err(invalid("STAGING_CAPACITY"));
            }
            s.staged.insert(staged.id.clone(), staged.clone());
            Ok(staged)
        })
    }
    /// Resume a persisted staging operation after worker loss.
    pub fn staged(&self, a: &Access, id: &str) -> Result<Staged> {
        if a.actor != a.target {
            return Err(Error::PermissionDenied);
        }
        self.tx(a, false, |s| {
            s.staged.get(id).cloned().ok_or(Error::NotFound)
        })
    }
    /// Only the owning namespace can reclaim expired, unpublished staging data.
    pub fn cleanup_staging(&self, a: &Access, now: u64) -> Result<usize> {
        if a.actor != a.target {
            return Err(Error::PermissionDenied);
        }
        self.tx(a, true, |s| {
            let before = s.staged.len();
            s.staged.retain(|_, value| now < value.expires_at);
            Ok(before - s.staged.len())
        })
    }
    pub async fn save(&self, a: &Access, staged: Staged, now: u64) -> Result<ArtifactRef> {
        let store = self.clone();
        let access = a.clone();
        tokio::task::spawn_blocking(move || store.save_staged(&access, staged, now))
            .await
            .map_err(|_| Error::Storage)?
    }

    fn save_staged(&self, a: &Access, staged: Staged, now: u64) -> Result<ArtifactRef> {
        if staged.owner != a.target {
            return Err(Error::PermissionDenied);
        }
        self.transaction(a, true, true, |s| {
            if let Some(existing) = s.blobs.get(&staged.id) {
                if existing.body != staged.body
                    || existing.reference.class != staged.class
                    || existing.reference.media_type != staged.media_type
                {
                    return Err(Error::Conflict);
                }
                return Ok(existing.reference.clone());
            }
            if s.staged.get(&staged.id) != Some(&staged) {
                return Err(Error::Conflict);
            }
            let policy = self.class(staged.class)?;
            if s.blobs
                .values()
                .filter(|b| b.reference.class == staged.class)
                .map(|b| b.body.inline_len())
                .sum::<usize>()
                .saturating_add(staged.body.inline_len())
                > policy.max_bytes
            {
                return Err(Error::StorageByteLimit);
            }
            if s.blobs.len() >= self.policy.max_entries {
                return Err(invalid("CAPACITY"));
            }
            s.artifact_revision = s.artifact_revision.checked_add(1).ok_or(Error::Conflict)?;
            let r = ArtifactRef {
                owner: a.target.clone(),
                id: staged.id,
                revision: s.artifact_revision,
                hash: staged.body.content_hash(),
                bytes: staged.body.length(),
                manifest: Self::snapshot_of(a, s).files,
                retention_until: now.saturating_add(policy.retention),
                class: staged.class,
                media_type: staged.media_type,
            };
            s.staged.remove(&r.id);
            s.blobs.insert(
                r.id.clone(),
                Blob {
                    reference: r.clone(),
                    body: staged.body,
                    completion: None,
                },
            );
            Ok(r)
        })
    }
    pub async fn artifact(&self, a: &Access, id: &str) -> Result<ArtifactRef> {
        let this = self.clone();
        let a = a.to_owned();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let id = &id;
            this.tx(a, false, |s| {
                Ok(s.blobs.get(id).ok_or(Error::NotFound)?.reference.clone())
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn validate<V: TargetValidator + 'static>(
        &self,
        a: &Access,
        target: &Target,
        validator: Arc<V>,
    ) -> Result<Evidence> {
        let store = self.clone();
        let a = a.clone();
        let target = target.clone();
        tokio::task::spawn_blocking(move || store.validate_sync(&a, &target, validator.as_ref()))
            .await
            .map_err(|_| Error::Storage)?
    }
    fn validate_sync(
        &self,
        a: &Access,
        target: &Target,
        validator: &impl TargetValidator,
    ) -> Result<Evidence> {
        self.tx(a, false, |s| Self::check_target(a, s, target))?;
        let diagnostics = validator.check(target)?;
        let key = validator.key();
        let receipt = ValidationReceipt {
            repairable: diagnostics_agent_repairable(&diagnostics),
            hash: digest(&target.output()),
            basis_revision: target.basis_revision,
            config_version: target.config_version.clone(),
            validator: key.name,
            validator_version: key.version,
            passed: !diagnostics
                .iter()
                .any(|d| d.severity != "info" && d.severity != "warning"),
            diagnostics,
        };
        let evidence = Evidence {
            id: uuid::Uuid::new_v4().to_string(),
            target_hash: target.hash(),
            receipt,
        };
        self.tx(a, true, |s| {
            Self::check_target(a, s, target)?;
            if s.evidence.len() >= self.policy.max_entries {
                return Err(invalid("EVIDENCE_CAPACITY"));
            }
            s.evidence.insert(evidence.id.clone(), evidence.clone());
            Ok(evidence)
        })
    }
    /// Current target includes current basis/config supplied by the trusted owner, not Agent.
    pub async fn finalize_target(
        &self,
        a: &Access,
        current: &Target,
        evidence: &[Evidence],
        required: &[ValidatorKey],
    ) -> Result<String> {
        let this = self.clone();
        let a = a.to_owned();
        let current = current.to_owned();
        let evidence = evidence.to_owned();
        let required = required.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let current = &current;
            let evidence = &evidence;
            let required = &required;
            this.finalize_sync(a, current, evidence, required)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    fn finalize_sync(
        &self,
        a: &Access,
        current: &Target,
        evidence: &[Evidence],
        required: &[ValidatorKey],
    ) -> Result<String> {
        if required.is_empty() {
            return Err(invalid("VALIDATORS_REQUIRED"));
        }
        self.tx(a, true, |s| {
            Self::check_target(a, s, current)?;
            for key in required {
                if !evidence.iter().any(|e| {
                    s.evidence.get(&e.id) == Some(e)
                        && e.target_hash == current.hash()
                        && e.receipt.passed
                        && e.receipt.hash == digest(&current.output())
                        && e.receipt.basis_revision == current.basis_revision
                        && e.receipt.config_version == current.config_version
                        && e.receipt.validator == key.name
                        && e.receipt.validator_version == key.version
                }) {
                    return Err(Error::Conflict);
                }
            }
            let key = digest(&json!([current, required]));
            if !s.completions.contains_key(&key) && s.completions.len() >= self.policy.max_entries {
                return Err(invalid("COMPLETION_CAPACITY"));
            }
            let id = s
                .completions
                .entry(key)
                .or_insert_with(|| uuid::Uuid::new_v4().to_string())
                .clone();
            let final_bytes = s
                .blobs
                .values()
                .filter(|b| {
                    b.completion.is_some()
                        || current.artifacts.iter().any(|r| r.id == b.reference.id)
                })
                .map(|b| b.reference.bytes)
                .fold(0u64, u64::saturating_add);
            if final_bytes > self.class(DataClass::Final)?.max_bytes as u64 {
                return Err(Error::StorageByteLimit);
            }
            for r in &current.artifacts {
                let blob = s.blobs.get_mut(&r.id).ok_or(Error::NotFound)?;
                if blob
                    .completion
                    .as_ref()
                    .is_some_and(|previous| previous != &id)
                {
                    return Err(Error::Conflict);
                }
                blob.completion = Some(id.clone());
            }
            Ok(id)
        })
    }
    pub async fn context(&self, a: &Access) -> Result<ContextState> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            this.tx(a, false, |s| Ok(s.context.clone()))
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn append_context(&self, a: &Access, item: ContextItem) -> Result<ContextState> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            this.tx(a, true, |s| {
                let mut next = s.context.clone();
                next.high_water += 1;
                next.revision += 1;
                next.facts.push(item.clone());
                next.history.push(item);
                if serde_json::to_vec(&next).map_err(|_| Error::Storage)?.len()
                    > this.class(DataClass::Checkpoint)?.max_bytes
                {
                    return Err(Error::StorageByteLimit);
                }
                s.context = next.clone();
                Ok(next)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    pub async fn commit_compaction(
        &self,
        a: &Access,
        base: &ContextState,
        summary: &str,
        complete: bool,
    ) -> Result<ContextState> {
        let this = self.clone();
        let a = a.to_owned();
        let base = base.to_owned();
        let summary = summary.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let base = &base;
            let summary = &summary;
            if !complete || summary.is_empty() {
                return Err(invalid("PARTIAL_SUMMARY"));
            }
            this.tx(a, true, |s| {
                if &s.context != base {
                    return Err(Error::Conflict);
                }
                let mut next = base.clone();
                next.revision += 1;
                next.summary = Some(summary.into());
                next.history = vec![ContextItem {
                    source: Source::Summary,
                    value: json!(summary),
                }];
                if serde_json::to_vec(&next).map_err(|_| Error::Storage)?.len()
                    > this.class(DataClass::Checkpoint)?.max_bytes
                {
                    return Err(Error::StorageByteLimit);
                }
                s.context = next.clone();
                Ok(next)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}
pub trait WorkspaceStore: Send + Sync {
    fn snapshot(
        &self,
        a: &Access,
    ) -> impl std::future::Future<Output = Result<WorkspaceSnapshot>> + Send;
    fn list(
        &self,
        a: &Access,
        cursor: Option<String>,
        limit: usize,
    ) -> impl std::future::Future<Output = Result<Page<FileVersion>>> + Send;
    fn read(
        &self,
        a: &Access,
        path: &str,
        revision: u64,
        offset: u64,
        length: usize,
    ) -> impl std::future::Future<Output = Result<ByteRange>> + Send {
        self.read_reserved(a, path, revision, offset, length, None)
    }
    /// Read a range using the caller's admitted capacity when supplied.
    fn read_reserved(
        &self,
        a: &Access,
        path: &str,
        revision: u64,
        offset: u64,
        length: usize,
        reservation: Option<MemoryReservation>,
    ) -> impl std::future::Future<Output = Result<ByteRange>> + Send;

    /// Read a single pinned file using bounded range requests.
    fn read_workspace_body(
        &self,
        access: &Access,
        file: &FileVersion,
        max_chunk: usize,
        max_bytes: usize,
    ) -> impl std::future::Future<Output = Result<PreparedBytes>> + Send {
        self.read_workspace_body_reserved(access, file, max_chunk, max_bytes, None)
    }

    /// Implementations that offload reading must move the reservation into the
    /// submitted task so a cancelled waiter cannot release live input bytes.
    fn read_workspace_body_reserved(
        &self,
        access: &Access,
        file: &FileVersion,
        max_chunk: usize,
        max_bytes: usize,
        reservation: Option<MemoryReservation>,
    ) -> impl std::future::Future<Output = Result<PreparedBytes>> + Send {
        async move {
            let length = body_length(file.bytes, max_chunk, max_bytes)?;
            let peak = chunked_read_peak_bytes(file.bytes, max_chunk)?;
            let reservation = match reservation {
                Some(reservation) if reservation.weight_bytes() >= peak => reservation,
                Some(_) => return Err(Error::RequestByteLimit),
                None => preparation::default_budget().reserve_bytes(peak).await?,
            };
            let mut bytes = Vec::with_capacity(length);
            while bytes.len() < length {
                let chunk = (length - bytes.len()).min(max_chunk);
                let part = self
                    .read_reserved(
                        access,
                        &file.path,
                        file.revision,
                        bytes.len() as u64,
                        chunk,
                        Some(reservation.clone()),
                    )
                    .await?;
                if part.total != file.bytes
                    || part.offset != bytes.len() as u64
                    || part.bytes().is_empty()
                    || part.bytes().len() > chunk
                {
                    return Err(Error::Conflict);
                }
                bytes.extend_from_slice(part.bytes());
            }
            if content_digest(&bytes) != file.hash {
                return Err(Error::Conflict);
            }
            Ok(PreparedBytes::new(bytes, reservation))
        }
    }
    fn write(
        &self,
        a: &Access,
        path: &str,
        expected: Option<u64>,
        bytes: &[u8],
    ) -> impl std::future::Future<Output = Result<FileVersion>> + Send;
    fn delete(
        &self,
        a: &Access,
        path: &str,
        expected: u64,
    ) -> impl std::future::Future<Output = Result<()>> + Send;
    fn search(
        &self,
        a: &Access,
        query: &str,
        cursor: Option<String>,
        limit: usize,
        max_bytes: usize,
    ) -> impl std::future::Future<Output = Result<Page<Match>>> + Send;
    fn merge(
        &self,
        a: &Access,
        base: &WorkspaceSnapshot,
        changes: Vec<Change>,
    ) -> impl std::future::Future<Output = Result<WorkspaceSnapshot>> + Send;
}
fn chunked_read_peak_bytes(total: u64, max_chunk: usize) -> Result<usize> {
    let length = usize::try_from(total).map_err(|_| invalid("BODY_LIMIT"))?;
    length
        .checked_add(length.min(max_chunk))
        .ok_or(Error::RequestByteLimit)
}

fn body_length(bytes: u64, max_chunk: usize, max_bytes: usize) -> Result<usize> {
    let length = usize::try_from(bytes).map_err(|_| invalid("ATTACHMENT_BYTES_LIMIT"))?;
    if length == 0 || length > max_bytes || max_chunk == 0 {
        return Err(invalid("ATTACHMENT_BYTES_LIMIT"));
    }
    Ok(length)
}

impl WorkspaceStore for DataStore {
    async fn snapshot(&self, a: &Access) -> Result<WorkspaceSnapshot> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            this.tx(a, false, |s| Ok(Self::snapshot_of(a, s)))
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn list(
        &self,
        a: &Access,
        cursor: Option<String>,
        limit: usize,
    ) -> Result<Page<FileVersion>> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            if limit == 0 || limit > this.policy.max_entries {
                return Err(invalid("PAGE_LIMIT"));
            }
            this.tx(a, false, |s| {
                let start = decode_cursor(cursor, s.revision)?;
                let entries = s
                    .files
                    .values()
                    .skip(start)
                    .take(limit)
                    .map(|f| f.version.clone())
                    .collect::<Vec<_>>();
                let end = start + entries.len();
                let truncated = end < s.files.len();
                if start > s.files.len() {
                    return Err(invalid("CURSOR"));
                }
                Ok(Page {
                    entries,
                    next: truncated.then(|| format!("{}:{end}", s.revision)),
                    truncated,
                })
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn read_reserved(
        &self,
        a: &Access,
        path: &str,
        revision: u64,
        offset: u64,
        length: usize,
        reservation: Option<MemoryReservation>,
    ) -> Result<ByteRange> {
        logical_path(path)?;
        self.read_body_range(
            a,
            body::BodyLocation::Workspace {
                path: path.to_owned(),
                revision,
            },
            offset,
            length,
            reservation,
        )
        .await
    }

    async fn read_workspace_body_reserved(
        &self,
        access: &Access,
        file: &FileVersion,
        max_chunk: usize,
        max_bytes: usize,
        reservation: Option<MemoryReservation>,
    ) -> Result<PreparedBytes> {
        logical_path(&file.path)?;
        let file = file.clone();
        self.read_full_body(access, file.bytes, max_chunk, max_bytes, reservation, move |store, access| {
            store.tx(access, false, |state| {
                let current = state.files.get(&file.path).ok_or(Error::NotFound)?;
                if current.version != file {
                    return Err(Error::Conflict);
                }
                if matches!(&current.body, StoredBody::Inline(bytes) if content_digest(bytes) != file.hash) {
                    return Err(Error::Storage);
                }
                Ok(current.body.clone())
            })
        }).await
    }

    async fn write(
        &self,
        a: &Access,
        path: &str,
        expected: Option<u64>,
        bytes: &[u8],
    ) -> Result<FileVersion> {
        let this = self.clone();
        let a = a.to_owned();
        let path = path.to_owned();
        let bytes = bytes.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let path = &path;
            let bytes = &bytes;
            this.tx(a, true, |s| {
                let snap = this.apply(
                    a,
                    s,
                    s.revision,
                    vec![Change::Write {
                        path: path.into(),
                        expected,
                        bytes: bytes.to_vec(),
                    }],
                )?;
                snap.files
                    .into_iter()
                    .find(|f| f.path == path.as_str())
                    .ok_or(Error::Storage)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn delete(&self, a: &Access, path: &str, expected: u64) -> Result<()> {
        let this = self.clone();
        let a = a.to_owned();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let path = &path;
            this.tx(a, true, |s| {
                this.apply(
                    a,
                    s,
                    s.revision,
                    vec![Change::Delete {
                        path: path.into(),
                        expected,
                    }],
                )?;
                Ok(())
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn search(
        &self,
        a: &Access,
        query: &str,
        cursor: Option<String>,
        limit: usize,
        max_bytes: usize,
    ) -> Result<Page<Match>> {
        if query.is_empty()
            || query.len() > MAX_SEARCH_QUERY_BYTES
            || limit == 0
            || limit > self.policy.max_entries
            || max_bytes < MIN_SEARCH_BYTES
            || max_bytes > self.policy.max_read
        {
            return Err(invalid("SEARCH_LIMIT"));
        }
        let this = self.clone();
        let access = a.clone();
        let (revision, files) = tokio::task::spawn_blocking(move || {
            this.tx(&access, false, |state| {
                Ok((
                    state.revision,
                    state
                        .files
                        .values()
                        .map(|file| file.version.clone())
                        .collect::<Vec<_>>(),
                ))
            })
        })
        .await
        .map_err(|_| Error::Storage)??;
        let (start_file, start_line) = match cursor {
            None => (0, 0),
            Some(cursor) => {
                let (position, line) = cursor.rsplit_once(':').ok_or_else(|| invalid("CURSOR"))?;
                (
                    decode_cursor(Some(position.into()), revision)?,
                    line.parse::<usize>().map_err(|_| invalid("CURSOR"))?,
                )
            }
        };
        if start_file > files.len() {
            return Err(invalid("CURSOR"));
        }
        let scan_limit = self.class(DataClass::Workspace)?.max_bytes;
        let mut remaining = scan_limit;
        let mut entries = Vec::new();
        let mut next = None;
        // Keep the cursor length constant within the revision so that the
        // serialized result check covers any subsequent resume position.
        let file_width = files.len().to_string().len();
        let line_width = scan_limit.to_string().len();
        let cursor_at = |file: usize, line: usize| {
            format!("{revision}:{file:0file_width$}:{line:0line_width$}")
        };
        'files: for (file_index, file) in files.into_iter().enumerate().skip(start_file) {
            let size = usize::try_from(file.bytes).map_err(|_| invalid("SEARCH_SCAN_LIMIT"))?;
            if size > scan_limit {
                return Err(invalid("SEARCH_SCAN_LIMIT"));
            }
            if size > remaining {
                next = Some(cursor_at(file_index, 0));
                break;
            }
            remaining -= size;
            let bytes = self
                .read_workspace_body(a, &file, self.policy.max_read, scan_limit)
                .await?;
            let Ok(text) = std::str::from_utf8(&bytes) else {
                continue;
            };
            if text.contains('\0') {
                continue;
            }
            let skip = if file_index == start_file {
                start_line
            } else {
                0
            };
            for (line, text) in text.lines().enumerate().skip(skip) {
                if !text.contains(query) {
                    continue;
                }
                let resume = cursor_at(file_index, line);
                if entries.len() == limit {
                    next = Some(resume);
                    break 'files;
                }
                entries.push(Match {
                    path: file.path.clone(),
                    line: line + 1,
                    text: text.into(),
                });
                let trial_page = Page {
                    entries,
                    next: Some(resume),
                    truncated: true,
                };
                let fits = serde_json::to_vec(&trial_page)
                    .map_err(|_| Error::Storage)?
                    .len()
                    <= max_bytes;
                entries = trial_page.entries;
                if !fits {
                    entries.pop();
                    if entries.is_empty() {
                        return Err(invalid("SEARCH_MATCH_TOO_LARGE"));
                    }
                    next = trial_page.next;
                    break 'files;
                }
            }
        }
        Ok(Page {
            entries,
            truncated: next.is_some(),
            next,
        })
    }
    async fn merge(
        &self,
        a: &Access,
        base: &WorkspaceSnapshot,
        changes: Vec<Change>,
    ) -> Result<WorkspaceSnapshot> {
        let this = self.clone();
        let a = a.to_owned();
        let base = base.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let base = &base;
            this.tx(a, true, |s| {
                if *base != Self::snapshot_of(a, s) {
                    return Err(Error::Conflict);
                }
                this.apply(a, s, base.revision, changes)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}
fn decode_cursor(cursor: Option<String>, revision: u64) -> Result<usize> {
    match cursor {
        None => Ok(0),
        Some(c) => {
            let (r, n) = c.split_once(':').ok_or_else(|| invalid("CURSOR"))?;
            if r.parse::<u64>().ok() != Some(revision) {
                return Err(Error::Conflict);
            }
            n.parse().map_err(|_| invalid("CURSOR"))
        }
    }
}
pub trait ArtifactStore: Send + Sync {
    /// Persist owned staging before returning. Same ID/content/metadata is idempotent;
    /// different content or metadata is Conflict. Never extend expiry on retry.
    fn stage_named(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: &[u8],
        now: u64,
    ) -> impl std::future::Future<Output = Result<Staged>> + Send;
    /// Recover unpublished staging by its stable ID; owner access only.
    fn staged(
        &self,
        a: &Access,
        id: &str,
    ) -> impl std::future::Future<Output = Result<Staged>> + Send;
    /// Publish verified immutable bytes and manifest. Repeated saves return the
    /// original reference; a token alone must never authorize publication.
    fn save(
        &self,
        a: &Access,
        staged: Staged,
        now: u64,
    ) -> impl std::future::Future<Output = Result<ArtifactRef>> + Send;
    /// Peak byte weight for saving prepared bytes, including the input.
    fn prepared_save_peak_bytes(&self, length: usize) -> Result<usize> {
        length.checked_mul(3).ok_or(Error::RequestByteLimit)
    }

    /// Persist prepared bytes under their current reservation. Implementations
    /// that offload work must keep the reservation in the submitted task.
    fn save_prepared(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: PreparedBytes,
        now: u64,
    ) -> impl std::future::Future<Output = Result<ArtifactRef>> + Send;
    fn put(
        &self,
        a: &Access,
        bytes: &[u8],
        class: DataClass,
        now: u64,
    ) -> impl std::future::Future<Output = Result<ArtifactRef>> + Send;
    fn read_artifact(
        &self,
        a: &Access,
        artifact: &ArtifactRef,
        offset: u64,
        length: usize,
    ) -> impl std::future::Future<Output = Result<ByteRange>> + Send {
        self.read_artifact_reserved(a, artifact, offset, length, None)
    }
    /// Read an artifact range using the caller's admitted capacity when supplied.
    fn read_artifact_reserved(
        &self,
        a: &Access,
        artifact: &ArtifactRef,
        offset: u64,
        length: usize,
        reservation: Option<MemoryReservation>,
    ) -> impl std::future::Future<Output = Result<ByteRange>> + Send;

    fn read_artifact_body(
        &self,
        access: &Access,
        artifact: &ArtifactRef,
        max_chunk: usize,
        max_bytes: usize,
        reservation: Option<MemoryReservation>,
    ) -> impl std::future::Future<Output = Result<PreparedBytes>> + Send {
        async move {
            let length = body_length(artifact.bytes, max_chunk, max_bytes)?;
            let peak = chunked_read_peak_bytes(artifact.bytes, max_chunk)?;
            let reservation = match reservation {
                Some(reservation) if reservation.weight_bytes() >= peak => reservation,
                Some(_) => return Err(Error::RequestByteLimit),
                None => preparation::default_budget().reserve_bytes(peak).await?,
            };
            let mut bytes = Vec::with_capacity(length);
            while bytes.len() < length {
                let chunk = (length - bytes.len()).min(max_chunk);
                let part = self
                    .read_artifact_reserved(
                        access,
                        artifact,
                        bytes.len() as u64,
                        chunk,
                        Some(reservation.clone()),
                    )
                    .await?;
                if part.total != artifact.bytes
                    || part.offset != bytes.len() as u64
                    || part.bytes().is_empty()
                    || part.bytes().len() > chunk
                {
                    return Err(Error::Conflict);
                }
                bytes.extend_from_slice(part.bytes());
            }
            if content_digest(&bytes) != artifact.hash {
                return Err(Error::Conflict);
            }
            Ok(PreparedBytes::new(bytes, reservation))
        }
    }

    fn delete_artifact(
        &self,
        a: &Access,
        artifact: &ArtifactRef,
        now: u64,
    ) -> impl std::future::Future<Output = Result<Progress>> + Send;
}
impl ArtifactStore for DataStore {
    async fn stage_named(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: &[u8],
        now: u64,
    ) -> Result<Staged> {
        let this = self.clone();
        let a = a.clone();
        let bytes = bytes.to_vec();
        tokio::task::spawn_blocking(move || DataStore::stage_named(&this, &a, spec, &bytes, now))
            .await
            .map_err(|_| Error::Storage)?
    }
    async fn staged(&self, a: &Access, id: &str) -> Result<Staged> {
        let this = self.clone();
        let a = a.clone();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || DataStore::staged(&this, &a, &id))
            .await
            .map_err(|_| Error::Storage)?
    }
    async fn save(&self, a: &Access, staged: Staged, now: u64) -> Result<ArtifactRef> {
        DataStore::save(self, a, staged, now).await
    }
    async fn save_prepared(
        &self,
        a: &Access,
        spec: ArtifactSpec,
        bytes: PreparedBytes,
        now: u64,
    ) -> Result<ArtifactRef> {
        let store = self.clone();
        let access = a.clone();
        self.preparation_budget().check_reservation(
            bytes.reservation(),
            self.prepared_save_peak_bytes(bytes.len())?,
        )?;
        tokio::task::spawn_blocking(move || {
            let (bytes, _reservation) = bytes.into_parts();
            let staged = store.stage_named(&access, spec, &bytes, now)?;
            drop(bytes);
            store.save_staged(&access, staged, now)
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    async fn put(
        &self,
        a: &Access,
        bytes: &[u8],
        class: DataClass,
        now: u64,
    ) -> Result<ArtifactRef> {
        let this = self.clone();
        let a = a.to_owned();
        let bytes = bytes.to_owned();
        let access = a.clone();
        let staged = tokio::task::spawn_blocking(move || this.stage(&access, &bytes, class, now))
            .await
            .map_err(|_| Error::Storage)??;
        self.save(&a, staged, now).await
    }
    async fn read_artifact_reserved(
        &self,
        a: &Access,
        artifact: &ArtifactRef,
        offset: u64,
        length: usize,
        reservation: Option<MemoryReservation>,
    ) -> Result<ByteRange> {
        self.read_body_range(
            a,
            body::BodyLocation::Artifact(artifact.clone()),
            offset,
            length,
            reservation,
        )
        .await
    }

    async fn read_artifact_body(
        &self,
        access: &Access,
        artifact: &ArtifactRef,
        max_chunk: usize,
        max_bytes: usize,
        reservation: Option<MemoryReservation>,
    ) -> Result<PreparedBytes> {
        let artifact = artifact.clone();
        self.read_full_body(
            access,
            artifact.bytes,
            max_chunk,
            max_bytes,
            reservation,
            move |store, access| {
                let location = body::BodyLocation::Artifact(artifact);
                store.with_body_at(access, &location, |body, hash| {
                    if body.content_hash() != hash {
                        return Err(Error::Conflict);
                    }
                    Ok(body.clone())
                })
            },
        )
        .await
    }

    async fn delete_artifact(&self, a: &Access, r: &ArtifactRef, now: u64) -> Result<Progress> {
        let this = self.clone();
        let a = a.to_owned();
        let r = r.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let r = &r;
            this.tx(a, true, |s| {
                if r.owner != a.target {
                    return Err(Error::PermissionDenied);
                }
                let p = this.class(r.class)?;
                if !p.deletable || now < r.retention_until {
                    return Err(Error::PermissionDenied);
                }
                if let Some(b) = s.blobs.get(&r.id) {
                    if b.completion.is_some()
                        && (!this.class(DataClass::Final)?.deletable
                            || now
                                < r.retention_until
                                    .saturating_add(this.class(DataClass::Final)?.retention))
                    {
                        return Err(Error::PermissionDenied);
                    }
                    if b.reference != *r {
                        return Err(Error::Conflict);
                    }
                    s.blobs.remove(&r.id);
                }
                Ok(Progress::Confirmed)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}
impl DataStore {
    /// Host supplied purpose and constraints remain separate from model summaries.
    pub async fn context_contract(
        &self,
        a: &Access,
        expected: u64,
        purpose: String,
        constraints: Vec<String>,
        unfinished: Vec<String>,
        artifacts: Vec<ArtifactRef>,
    ) -> Result<ContextState> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            this.tx(a, true, |s| {
                if s.context.revision != expected {
                    return Err(Error::Conflict);
                }
                for r in &artifacts {
                    if r.owner != a.target || s.blobs.get(&r.id).map(|b| &b.reference) != Some(r) {
                        return Err(Error::PermissionDenied);
                    }
                }
                let mut next = s.context.clone();
                next.revision += 1;
                next.purpose = purpose;
                next.constraints = constraints;
                next.unfinished = unfinished;
                next.artifacts = artifacts;
                if serde_json::to_vec(&next).map_err(|_| Error::Storage)?.len()
                    > this.class(DataClass::Checkpoint)?.max_bytes
                {
                    return Err(Error::StorageByteLimit);
                }
                s.context = next.clone();
                Ok(next)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    /// Establish a monotonic retention boundary. Host supplies the trusted clock.
    pub async fn retain(&self, a: &Access, class: DataClass, now: u64) -> Result<u64> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            this.tx(a, true, |s| {
                let until = now.saturating_add(this.class(class)?.retention);
                let r = s.retention.entry(class).or_default();
                *r = (*r).max(until);
                Ok(*r)
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
    /// Explicit cleanup, never an inference from Run termination or a timeout.
    pub async fn cleanup_class(
        &self,
        a: &Access,
        class: DataClass,
        expected: u64,
        now: u64,
    ) -> Result<Progress> {
        let this = self.clone();
        let a = a.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            if a.actor != a.target {
                return Err(Error::PermissionDenied);
            }
            this.tx(a, true, |s| {
                if s.revision != expected {
                    return Err(Error::Conflict);
                }
                if !this.class(class)?.deletable || s.retention.get(&class).is_none_or(|n| now < *n)
                {
                    return Err(Error::PermissionDenied);
                }
                match class {
                    DataClass::Workspace => {
                        s.files.clear();
                        s.grants.clear();
                        s.revision += 1;
                    }
                    DataClass::Checkpoint => {
                        s.context = ContextState {
                            revision: s.context.revision + 1,
                            ..ContextState::default()
                        };
                    }
                    _ => {}
                }
                s.blobs.retain(|_, b| {
                    b.reference.class != class
                        || now < b.reference.retention_until
                        || b.completion.is_some()
                });
                s.staged
                    .retain(|_, staged| staged.class != class || now < staged.expires_at);
                Ok(
                    if s.blobs.values().any(|b| b.reference.class == class)
                        || s.staged.values().any(|staged| staged.class == class)
                    {
                        Progress::Pending
                    } else {
                        Progress::Confirmed
                    },
                )
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}
/// Driver adapters use exactly the same evidence and finalization contract for
/// structured decisions and file-backed results. References are host-bound.
pub struct DataValidator<V, S = DataStore> {
    pub store: S,
    pub access: Access,
    pub validator: V,
    pub workspace: bool,
    pub artifacts: Vec<ArtifactRef>,
}
pub struct DataFinalizer<S = DataStore> {
    pub store: S,
    pub access: Access,
    pub required: Vec<ValidatorKey>,
    pub workspace: bool,
    pub artifacts: Vec<ArtifactRef>,
}
impl DataStore {
    fn run_target(
        &self,
        a: &Access,
        r: &RunRecord,
        value: Value,
        workspace: bool,
        artifacts: Vec<ArtifactRef>,
    ) -> Result<Target> {
        if a.actor.owner != r.handle {
            return Err(Error::PermissionDenied);
        }
        let snapshot = if workspace {
            Some(self.tx(a, false, |s| Ok(Self::snapshot_of(a, s)))?)
        } else {
            None
        };
        Ok(Target {
            snapshot,
            artifacts,
            value,
            basis_revision: r.spec.basis_revision,
            config_version: r.spec.config_version.clone(),
        })
    }
}
impl<V: TargetValidator, S: EvidenceStore> Validator for DataValidator<V, S> {
    fn validate(&self, run: &RunRecord, candidate: &Value) -> Result<ValidationReceipt> {
        let target = self.store.run_target(
            &self.access,
            run,
            candidate.clone(),
            self.workspace,
            self.artifacts.clone(),
        )?;
        Ok(self
            .store
            .validate_sync(&self.access, &target, &self.validator)?
            .receipt)
    }
}
impl<S: EvidenceStore> Finalizer for DataFinalizer<S> {
    fn finalize(
        &self,
        run: &RunRecord,
        candidate: Value,
        receipt: ValidationReceipt,
    ) -> Result<Completion> {
        if !receipt.passed {
            return Err(invalid("VALIDATION_FAILED"));
        }
        let target = self.store.run_target(
            &self.access,
            run,
            candidate.clone(),
            self.workspace,
            self.artifacts.clone(),
        )?;
        let evidence = self.store.evidence(&self.access, &target)?;
        if !evidence.iter().any(|e| e.receipt == receipt) {
            return Err(Error::Conflict);
        }
        let id = self
            .store
            .finalize_sync(&self.access, &target, &evidence, &self.required)?;
        Ok(Completion {
            id,
            output: candidate,
            receipt,
        })
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArtifactStatus {
    Saved,
    Finalized { completion_id: String },
}
impl DataStore {
    pub async fn artifact_status(&self, a: &Access, r: &ArtifactRef) -> Result<ArtifactStatus> {
        let this = self.clone();
        let a = a.to_owned();
        let r = r.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let r = &r;
            this.tx(a, false, |s| {
                if r.owner != a.target {
                    return Err(Error::PermissionDenied);
                }
                let b = s.blobs.get(&r.id).ok_or(Error::NotFound)?;
                if b.reference != *r {
                    return Err(Error::Conflict);
                }
                Ok(match &b.completion {
                    None => ArtifactStatus::Saved,
                    Some(id) => ArtifactStatus::Finalized {
                        completion_id: id.clone(),
                    },
                })
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum StoredOutput {
    Inline(Value),
    External {
        artifact: ArtifactRef,
        preview: ByteRange,
    },
}
impl DataStore {
    /// Stable per-operation external output, so recovery does not create new blobs.
    pub async fn store_output(
        &self,
        a: &Access,
        operation: &str,
        value: Value,
        inline_limit: usize,
        now: u64,
    ) -> Result<StoredOutput> {
        if inline_limit > self.policy.max_read || inline_limit == 0 {
            return Err(invalid("OUTPUT_LIMIT"));
        }
        let bytes = serde_json::to_vec(&value).map_err(|_| Error::Storage)?;
        if bytes.len() <= inline_limit {
            return Ok(StoredOutput::Inline(value));
        }
        let store = self.clone();
        let access = a.clone();
        let id = digest(&json!([a.target, operation, "output"]));
        let staged = tokio::task::spawn_blocking(move || {
            store.stage_raw(
                &access,
                ArtifactSpec {
                    id,
                    media_type: "application/json".into(),
                    class: DataClass::Intermediate,
                },
                &bytes,
                now,
            )
        })
        .await
        .map_err(|_| Error::Storage)??;
        let artifact = self.save(a, staged, now).await?;
        let preview = self.read_artifact(a, &artifact, 0, inline_limit).await?;
        Ok(StoredOutput::External { artifact, preview })
    }
}
impl DataStore {
    /// Explicit sharing with a child Agent in the same Run. Only namespace owner
    /// can issue this capability; a model cannot select a different actor.
    pub async fn share_agent(
        &self,
        a: &Access,
        child_agent: &str,
        write: bool,
        revision: u64,
    ) -> Result<Access> {
        let this = self.clone();
        let a = a.to_owned();
        let child_agent = child_agent.to_owned();
        tokio::task::spawn_blocking(move || {
            let this = &this;
            let a = &a;
            let child_agent = &child_agent;
            if a.actor != a.target || child_agent.as_str() == a.target.agent {
                return Err(Error::PermissionDenied);
            }
            let actor = Namespace {
                owner: a.target.owner.clone(),
                agent: child_agent.into(),
            };
            actor.key()?;
            this.tx(a, true, |s| {
                if s.revision != revision {
                    return Err(Error::Conflict);
                }
                let id = uuid::Uuid::new_v4().to_string();
                if s.grants.len() >= this.policy.max_entries {
                    return Err(invalid("GRANT_CAPACITY"));
                }
                s.grants.insert(
                    id.clone(),
                    Grant {
                        actor: actor.clone(),
                        revision,
                        artifact_revision: s.artifact_revision,
                        context_revision: s.context.revision,
                        write,
                    },
                );
                Ok(Access {
                    actor,
                    target: a.target.clone(),
                    grant: Some(id),
                })
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }
}

/// Synchronous evidence boundary. Runtime and ValidationTool offload it via spawn_blocking.
/// Direct callers must supply the same boundary for blocking/network implementations.
/// Implementations must compare current target and persisted evidence atomically
/// when publishing the completion marker.
pub trait EvidenceStore: Send + Sync {
    fn run_target(
        &self,
        a: &Access,
        run: &RunRecord,
        value: Value,
        workspace: bool,
        artifacts: Vec<ArtifactRef>,
    ) -> Result<Target>;
    fn validate_sync(
        &self,
        a: &Access,
        target: &Target,
        validator: &impl TargetValidator,
    ) -> Result<Evidence>;
    fn evidence(&self, a: &Access, target: &Target) -> Result<Vec<Evidence>>;
    fn finalize_sync(
        &self,
        a: &Access,
        current: &Target,
        evidence: &[Evidence],
        required: &[ValidatorKey],
    ) -> Result<String>;
}
impl EvidenceStore for DataStore {
    fn run_target(
        &self,
        a: &Access,
        run: &RunRecord,
        value: Value,
        workspace: bool,
        artifacts: Vec<ArtifactRef>,
    ) -> Result<Target> {
        DataStore::run_target(self, a, run, value, workspace, artifacts)
    }
    fn validate_sync(
        &self,
        a: &Access,
        target: &Target,
        validator: &impl TargetValidator,
    ) -> Result<Evidence> {
        DataStore::validate_sync(self, a, target, validator)
    }
    fn evidence(&self, a: &Access, target: &Target) -> Result<Vec<Evidence>> {
        self.tx(a, false, |s| {
            Ok(s.evidence
                .values()
                .filter(|e| e.target_hash == target.hash())
                .cloned()
                .collect())
        })
    }
    fn finalize_sync(
        &self,
        a: &Access,
        current: &Target,
        evidence: &[Evidence],
        required: &[ValidatorKey],
    ) -> Result<String> {
        DataStore::finalize_sync(self, a, current, evidence, required)
    }
}
/// Additional standard tool operations; adapters may implement these directly
/// or use DataStore with a NamespaceBackend to reuse the reference algorithms.
/// FileTool treats workspace Conflict as an atomic CAS/input mismatch and
/// NotFound as a missing requested path. Adapters must report backend failures
/// or uncertain writes as Storage (never disguise them as these input errors).
pub trait StandardToolStore: WorkspaceStore + ArtifactStore {
    fn preparation_budget(&self) -> &preparation::MemoryBudget {
        preparation::default_budget()
    }
    /// Peak byte weight to compose with other preparation allocations before reading.
    fn body_read_peak_bytes(&self, bytes: u64, max_chunk: usize) -> Result<usize> {
        chunked_read_peak_bytes(bytes, max_chunk)
    }
    fn policy(&self) -> &StoragePolicy;
    fn exact_replace(
        &self,
        a: &Access,
        expected: u64,
        edits: Vec<ExactEdit>,
    ) -> impl std::future::Future<Output = Result<WorkspaceSnapshot>> + Send;
    fn store_output(
        &self,
        a: &Access,
        operation: &str,
        value: Value,
        inline_limit: usize,
        now: u64,
    ) -> impl std::future::Future<Output = Result<StoredOutput>> + Send;
}
impl StandardToolStore for DataStore {
    fn preparation_budget(&self) -> &preparation::MemoryBudget {
        self.preparation_budget
            .as_ref()
            .unwrap_or_else(|| preparation::default_budget())
    }
    fn body_read_peak_bytes(&self, bytes: u64, max_chunk: usize) -> Result<usize> {
        self.full_read_peak_bytes(bytes, max_chunk)
    }
    fn policy(&self) -> &StoragePolicy {
        DataStore::policy(self)
    }
    async fn exact_replace(
        &self,
        a: &Access,
        expected: u64,
        edits: Vec<ExactEdit>,
    ) -> Result<WorkspaceSnapshot> {
        DataStore::exact_replace(self, a, expected, edits).await
    }
    async fn store_output(
        &self,
        a: &Access,
        operation: &str,
        value: Value,
        inline_limit: usize,
        now: u64,
    ) -> Result<StoredOutput> {
        DataStore::store_output(self, a, operation, value, inline_limit, now).await
    }
}

/// Context is a separate CAS boundary from workspace and artifact publication.
pub trait ContextStore: Send + Sync {
    fn context(
        &self,
        access: &Access,
    ) -> impl std::future::Future<Output = Result<ContextState>> + Send;
    fn append_context(
        &self,
        access: &Access,
        item: ContextItem,
    ) -> impl std::future::Future<Output = Result<ContextState>> + Send;
    fn commit_compaction(
        &self,
        access: &Access,
        base: &ContextState,
        summary: &str,
        complete: bool,
    ) -> impl std::future::Future<Output = Result<ContextState>> + Send;
}
impl ContextStore for DataStore {
    async fn context(&self, access: &Access) -> Result<ContextState> {
        DataStore::context(self, access).await
    }
    async fn append_context(&self, access: &Access, item: ContextItem) -> Result<ContextState> {
        DataStore::append_context(self, access, item).await
    }
    async fn commit_compaction(
        &self,
        access: &Access,
        base: &ContextState,
        summary: &str,
        complete: bool,
    ) -> Result<ContextState> {
        DataStore::commit_compaction(self, access, base, summary, complete).await
    }
}

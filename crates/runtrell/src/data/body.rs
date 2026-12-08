// SPDX-License-Identifier: Apache-2.0
use super::*;
use sha2::{Digest, Sha256};
use std::{collections::VecDeque, ops::Range};

const VERIFIED_BODY_CAPACITY: usize = 256;
pub(super) type VerifiedBodies = VecDeque<(Namespace, ExternalBody)>;

/// An immutable version in the host's file service. The identifier is opaque
/// and must never be interpreted as a URL or a filesystem path by Runtrell.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExternalBody {
    pub version_id: String,
    pub media_type: String,
    pub bytes: u64,
    pub hash: String,
}

impl ExternalBody {
    pub(super) fn validate(&self) -> Result<()> {
        if self.version_id.is_empty()
            || self.version_id.len() > 1024
            || self.media_type.is_empty()
            || self.media_type.len() > 127
            || self.bytes == 0
            || self.hash.len() != 64
            || !self
                .hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        {
            return Err(invalid("EXTERNAL_BODY_METADATA"));
        }
        Ok(())
    }
}

/// Range access to an immutable body. Implementations must authorize every
/// call using the trusted actor and namespace and return exactly the requested
/// interval of the specified version. After verifying the body, a DataStore
/// can trust the same immutable version for subsequent reads. The caller runs
/// this method on a blocking thread.
pub trait BodySource: Send + Sync {
    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: Range<u64>,
    ) -> Result<Vec<u8>>;

    /// Idempotently put an immutable derived version scoped to the namespace.
    /// An existing different body under the same version is a conflict.
    fn put(&self, _access: &Access, _body: &ExternalBody, _bytes: &[u8]) -> Result<()> {
        Err(Error::Unsupported("derived body storage".into()))
    }

    /// Delete a derived version after the host has verified it is unreferenced.
    /// Originals follow the host file service's lifecycle.
    fn delete(&self, _access: &Access, _body: &ExternalBody) -> Result<()> {
        Err(Error::Unsupported("derived body deletion".into()))
    }
}

type MemoryBodies = BTreeMap<(Namespace, String), Arc<[u8]>>;

/// In-process reference implementation for tests and disposable environments.
#[derive(Default)]
pub struct MemoryBodySource(Mutex<MemoryBodies>);

impl MemoryBodySource {
    pub fn insert(&self, access: &Access, body: &ExternalBody, bytes: Vec<u8>) -> Result<()> {
        if access.actor() != access.namespace() {
            return Err(Error::PermissionDenied);
        }
        body.validate()?;
        if bytes.len() as u64 != body.bytes || content_digest(&bytes) != body.hash {
            return Err(Error::Conflict);
        }
        let mut bodies = self.0.lock().map_err(|_| Error::Storage)?;
        let key = (access.namespace().clone(), body.version_id.clone());
        match bodies.entry(key) {
            std::collections::btree_map::Entry::Vacant(entry) => {
                entry.insert(bytes.into());
                Ok(())
            }
            std::collections::btree_map::Entry::Occupied(entry) if **entry.get() == bytes => Ok(()),
            _ => Err(Error::Conflict),
        }
    }
}

impl BodySource for MemoryBodySource {
    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: Range<u64>,
    ) -> Result<Vec<u8>> {
        if access.actor() != access.namespace() && access.grant.is_none() {
            return Err(Error::PermissionDenied);
        }
        let bytes = self
            .0
            .lock()
            .map_err(|_| Error::Storage)?
            .get(&(access.namespace().clone(), body.version_id.clone()))
            .cloned()
            .ok_or(Error::NotFound)?;
        let start = usize::try_from(range.start).map_err(|_| invalid("RANGE"))?;
        let end = usize::try_from(range.end).map_err(|_| invalid("RANGE"))?;
        Ok(bytes.get(start..end).ok_or(Error::Conflict)?.to_vec())
    }

    fn put(&self, access: &Access, body: &ExternalBody, bytes: &[u8]) -> Result<()> {
        self.insert(access, body, bytes.to_vec())
    }

    fn delete(&self, access: &Access, body: &ExternalBody) -> Result<()> {
        if access.actor() != access.namespace() {
            return Err(Error::PermissionDenied);
        }
        self.0
            .lock()
            .map_err(|_| Error::Storage)?
            .remove(&(access.namespace().clone(), body.version_id.clone()));
        Ok(())
    }
}

impl DataStore {
    pub fn with_body_source(mut self, source: Arc<dyn BodySource>) -> Self {
        self.body_source = Some(source);
        self.verified_bodies = Arc::default();
        if self.inline_body_limit == usize::MAX {
            self.inline_body_limit = self.policy.max_read;
        }
        self
    }

    /// Set the per-body inline cap for new workspace writes and artifacts.
    /// Checkpoint receipts use their separate metadata capacity.
    pub fn with_inline_body_limit(mut self, bytes: usize) -> Self {
        self.inline_body_limit = bytes;
        self
    }

    pub(super) fn stage_body(
        &self,
        access: &Access,
        spec: &ArtifactSpec,
        bytes: &[u8],
    ) -> Result<StoredBody> {
        if spec.class == DataClass::Checkpoint || bytes.len() <= self.inline_body_limit {
            return Ok(StoredBody::Inline(bytes.to_vec()));
        }
        let source = self
            .body_source
            .as_ref()
            .ok_or_else(|| Error::Unsupported("derived body storage".into()))?;
        let hash = content_digest(bytes);
        let body = ExternalBody {
            version_id: format!(
                "derived-{}",
                digest(&json!([access.namespace(), spec.id, spec.media_type, hash]))
            ),
            media_type: spec.media_type.clone(),
            bytes: bytes.len() as u64,
            hash,
        };
        body.validate()?;
        source.put(access, &body, bytes)?;
        Ok(StoredBody::External(body))
    }

    pub(super) fn read_stored_body(
        &self,
        access: &Access,
        body: &StoredBody,
        offset: u64,
        length: usize,
        max: usize,
    ) -> Result<ByteRange> {
        match body {
            StoredBody::Inline(bytes) => range(bytes, offset, length, max),
            StoredBody::External(body) => {
                if length == 0 || length > max {
                    return Err(invalid("RANGE_LIMIT"));
                }
                if offset > body.bytes {
                    return Err(invalid("RANGE"));
                }
                let end = offset.saturating_add(length as u64).min(body.bytes);
                let bytes = self.verified_range(access, body, offset..end, max)?;
                Ok(ByteRange {
                    bytes,
                    offset,
                    total: body.bytes,
                    truncated: end < body.bytes,
                })
            }
        }
    }

    /// Link host-authenticated metadata without opening or uploading the body.
    /// The namespace owner must have independently authorized the file version.
    pub async fn link_external(
        &self,
        access: &Access,
        path: &str,
        expected: Option<u64>,
        body: ExternalBody,
    ) -> Result<FileVersion> {
        if access.actor() != access.namespace() {
            return Err(Error::PermissionDenied);
        }
        body.validate()?;
        if self.body_source.is_none() {
            return Err(Error::Unsupported("external body source".into()));
        }
        let store = self.clone();
        let access = access.clone();
        let path = path.to_owned();
        tokio::task::spawn_blocking(move || {
            store.tx(&access, true, |state| {
                store.apply(
                    &access,
                    state,
                    state.revision,
                    vec![Change::LinkExternal {
                        path: path.clone(),
                        expected,
                        body,
                    }],
                )?;
                Ok(state.files[&path].version.clone())
            })
        })
        .await
        .map_err(|_| Error::Storage)?
    }

    pub(super) fn verified_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        wanted: Range<u64>,
        chunk_size: usize,
    ) -> Result<Vec<u8>> {
        let source = self
            .body_source
            .as_ref()
            .ok_or_else(|| Error::Unsupported("external body source".into()))?;
        if chunk_size == 0 || wanted.end > body.bytes || wanted.start > wanted.end {
            return Err(invalid("RANGE"));
        }
        let capacity = usize::try_from(wanted.end - wanted.start).map_err(|_| invalid("RANGE"))?;
        let mut output = Vec::with_capacity(capacity);
        let namespace = access.namespace();
        let matches_body =
            |(ns, verified): &(Namespace, ExternalBody)| ns == namespace && verified == body;
        let verified = self
            .verified_bodies
            .lock()
            .map_err(|_| Error::Storage)?
            .iter()
            .any(matches_body);
        let mut hasher = (!verified).then(Sha256::new);
        let scan = if verified {
            wanted.clone()
        } else {
            0..body.bytes
        };
        let mut start = scan.start;
        while start < scan.end {
            let end = start.saturating_add(chunk_size as u64).min(scan.end);
            let bytes = source.read_range(access, body, start..end)?;
            if bytes.len() as u64 != end - start {
                return Err(Error::Conflict);
            }
            if let Some(hasher) = &mut hasher {
                hasher.update(&bytes);
            }
            let first = wanted.start.max(start);
            let last = wanted.end.min(end);
            if first < last {
                output.extend_from_slice(&bytes[(first - start) as usize..(last - start) as usize]);
            }
            start = end;
        }
        if let Some(hasher) = hasher {
            if format!("{:x}", hasher.finalize()) != body.hash {
                return Err(Error::Conflict);
            }
            let mut verified = self.verified_bodies.lock().map_err(|_| Error::Storage)?;
            if !verified.iter().any(matches_body) {
                if verified.len() == VERIFIED_BODY_CAPACITY {
                    verified.pop_front();
                }
                verified.push_back((namespace.clone(), body.clone()));
            }
        }
        Ok(output)
    }
}

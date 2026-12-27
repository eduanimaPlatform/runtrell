// SPDX-License-Identifier: Apache-2.0
//! Optional image contracts, authorized resolution and ordinary single-operation tools.
use crate::{data::*, preparation::MemoryReservation, *};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{ops::Deref, sync::Arc};
mod formats;
mod svg;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageReference {
    Artifact(ArtifactRef),
    Workspace {
        namespace: Namespace,
        file: FileVersion,
        mime_type: String,
    },
    /// A deterministic selection from a pinned workspace PDF. Only the
    /// selection coordinates and expected output metadata are persisted.
    PdfSelection {
        source: PdfSelectionSource,
        pages: crate::attachments::PageRange,
        hash: String,
        bytes: u64,
    },
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PdfSelectionSource {
    Workspace {
        namespace: Namespace,
        file: FileVersion,
    },
    Artifact(ArtifactRef),
}

impl PdfSelectionSource {
    pub fn revision(&self) -> u64 {
        match self {
            Self::Workspace { file, .. } => file.revision,
            Self::Artifact(artifact) => artifact.revision,
        }
    }

    fn reference(&self) -> ImageReference {
        match self {
            Self::Workspace { namespace, file } => ImageReference::Workspace {
                namespace: namespace.clone(),
                file: file.clone(),
                mime_type: "application/pdf".into(),
            },
            Self::Artifact(artifact) => ImageReference::Artifact(artifact.clone()),
        }
    }
}

impl ImageReference {
    pub fn namespace(&self) -> &Namespace {
        match self {
            Self::Artifact(a) => &a.owner,
            Self::Workspace { namespace, .. } => namespace,
            Self::PdfSelection { source, .. } => match source {
                PdfSelectionSource::Artifact(artifact) => &artifact.owner,
                PdfSelectionSource::Workspace { namespace, .. } => namespace,
            },
        }
    }
    pub fn hash(&self) -> &str {
        match self {
            Self::Artifact(a) => &a.hash,
            Self::Workspace { file, .. } => &file.hash,
            Self::PdfSelection { hash, .. } => hash,
        }
    }
    pub fn bytes(&self) -> u64 {
        match self {
            Self::Artifact(a) => a.bytes,
            Self::Workspace { file, .. } => file.bytes,
            Self::PdfSelection { bytes, .. } => *bytes,
        }
    }
    pub fn mime(&self) -> &str {
        match self {
            Self::Artifact(a) => &a.media_type,
            Self::Workspace { mime_type, .. } => mime_type,
            Self::PdfSelection { .. } => "application/pdf",
        }
    }
    pub fn policy_target(&self) -> String {
        format!("image:{}", digest(&json!(self)))
    }
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImageLimits {
    pub max_image_bytes: usize,
    /// UTF-8 SVG source bytes, independent of raster dimensions and byte limits.
    pub max_svg_bytes: usize,
    pub max_request_bytes: usize,
    pub max_response_bytes: usize,
    pub max_images: usize,
    pub max_width: u32,
    pub max_height: u32,
    pub max_pixels: u64,
    pub allowed_mime: Vec<String>,
}
impl Default for ImageLimits {
    fn default() -> Self {
        Self {
            max_image_bytes: 8 * 1024 * 1024,
            max_svg_bytes: 8 * 1024 * 1024,
            max_request_bytes: 48 * 1024 * 1024,
            max_response_bytes: 48 * 1024 * 1024,
            max_images: 4,
            max_width: 8192,
            max_height: 8192,
            max_pixels: 16_777_216,
            allowed_mime: vec!["image/png".into()],
        }
    }
}
fn invalid(code: &str) -> Error {
    Error::Invalid(code.into())
}
impl ImageLimits {
    /// Check the requested output format against the permitted MIME types.
    /// A missing raster format denotes the separate SVG operation.
    pub fn check_output_format(&self, format: Option<ImageOutputFormat>) -> Result<()> {
        let requested = format.map_or("image/svg+xml", ImageOutputFormat::mime_type);
        if self.allowed_mime.iter().any(|mime| mime == requested) {
            return Ok(());
        }
        let formats: Vec<_> = self
            .allowed_mime
            .iter()
            .filter_map(|mime| match mime.as_str() {
                "image/png" => Some("png"),
                "image/jpeg" => Some("jpeg"),
                "image/webp" => Some("webp"),
                _ => None,
            })
            .collect();
        Err(Error::InvalidToolInput {
            path: "/output_format".into(),
            hint: if format.is_none() || formats.is_empty() {
                "Choose an image tool that supports the requested format.".into()
            } else {
                format!("Use one of these allowed values: {}.", formats.join(", "))
            },
        })
    }

    fn dimensions(&self, width: u32, height: u32) -> Result<(u32, u32)> {
        if width == 0
            || height == 0
            || width > self.max_width
            || height > self.max_height
            || u64::from(width) * u64::from(height) > self.max_pixels
        {
            return Err(invalid("IMAGE_DIMENSIONS_LIMIT"));
        }
        Ok((width, height))
    }
    pub fn decode(&self, mime: &str, data_base64: &str) -> Result<Vec<u8>> {
        let cap = if mime == "image/svg+xml" {
            self.max_svg_bytes
        } else {
            self.max_image_bytes
        };
        if data_base64.len() > cap.div_ceil(3).saturating_mul(4) {
            return Err(invalid("IMAGE_BYTES_LIMIT"));
        }
        let bytes = STANDARD
            .decode(data_base64)
            .map_err(|_| invalid("IMAGE_BASE64"))?;
        self.inspect_payload(mime, &bytes)?;
        Ok(bytes)
    }
    /// Transport validation only. SVG sanitization and publication acceptance belong to the host.
    pub fn inspect_payload(&self, mime: &str, bytes: &[u8]) -> Result<()> {
        if mime != "image/svg+xml" {
            return self.inspect(mime, bytes).map(|_| ());
        }
        if !self.allowed_mime.iter().any(|m| m == mime) {
            return Err(invalid("IMAGE_MIME_UNSUPPORTED"));
        }
        if bytes.len() > self.max_svg_bytes {
            return Err(invalid("IMAGE_BYTES_LIMIT"));
        }
        let xml = std::str::from_utf8(bytes).map_err(|_| invalid("SVG_UTF8"))?;
        svg::inspect(xml)
    }
    pub fn validate(&self) -> Result<()> {
        let wire = self
            .max_image_bytes
            .max(if self.allowed_mime.iter().any(|m| m == "image/svg+xml") {
                self.max_svg_bytes
            } else {
                0
            })
            .div_ceil(3)
            .checked_mul(4)
            .and_then(|n| n.checked_mul(self.max_images))
            .and_then(|n| n.checked_add(65536))
            .ok_or_else(|| invalid("IMAGE_LIMIT_CONFIGURATION"))?;
        if self.max_image_bytes == 0
            || self.max_svg_bytes == 0
            || self.max_images == 0
            || self.max_width == 0
            || self.max_height == 0
            || self.max_pixels == 0
            || self.allowed_mime.is_empty()
            || self.allowed_mime.iter().any(|m| {
                !matches!(
                    m.as_str(),
                    "image/png" | "image/jpeg" | "image/webp" | "image/svg+xml"
                )
            })
            || self.max_request_bytes < wire
            || self.max_response_bytes < wire
        {
            return Err(invalid("IMAGE_LIMIT_CONFIGURATION"));
        }
        Ok(())
    }
    /// Validate image container structure and dimensions without decoding pixels.
    /// Pixel/semantic validation belongs to the host's validator.
    pub fn inspect(&self, mime: &str, bytes: &[u8]) -> Result<(u32, u32)> {
        if bytes.len() > self.max_image_bytes {
            return Err(invalid("IMAGE_BYTES_LIMIT"));
        }
        if !self.allowed_mime.iter().any(|m| m == mime) {
            return Err(invalid("IMAGE_MIME_UNSUPPORTED"));
        }
        if mime != "image/png" {
            let (width, height) = match mime {
                "image/jpeg" => formats::jpeg(bytes)?,
                "image/webp" => formats::webp(bytes)?,
                _ => return Err(invalid("IMAGE_MIME_UNSUPPORTED")),
            };
            return self.dimensions(width, height);
        }
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(invalid("IMAGE_FORMAT"));
        }
        let mut offset = 8usize;
        let mut dimensions = None;
        let mut data = false;
        let mut ended_data = false;
        let mut palette = false;
        while offset.checked_add(12).is_some_and(|n| n <= bytes.len()) {
            let size = u32::from_be_bytes(bytes[offset..offset + 4].try_into().unwrap()) as usize;
            let end = offset
                .checked_add(12)
                .and_then(|n| n.checked_add(size))
                .filter(|n| *n <= bytes.len())
                .ok_or_else(|| invalid("IMAGE_FORMAT"))?;
            let kind = &bytes[offset + 4..offset + 8];
            let payload = &bytes[offset + 8..end - 4];
            let expected = u32::from_be_bytes(bytes[end - 4..end].try_into().unwrap());
            let mut crc = !0u32;
            for b in &bytes[offset + 4..end - 4] {
                crc ^= u32::from(*b);
                for _ in 0..8 {
                    crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
                }
            }
            if !crc != expected || !kind.iter().all(u8::is_ascii_alphabetic) {
                return Err(invalid("IMAGE_FORMAT"));
            }
            match kind {
                b"IHDR" if offset == 8 && size == 13 => {
                    let width = u32::from_be_bytes(payload[..4].try_into().unwrap());
                    let height = u32::from_be_bytes(payload[4..8].try_into().unwrap());
                    self.dimensions(width, height)?;
                    let depth_ok = match payload[9] {
                        0 => matches!(payload[8], 1 | 2 | 4 | 8 | 16),
                        2 | 4 | 6 => matches!(payload[8], 8 | 16),
                        3 => matches!(payload[8], 1 | 2 | 4 | 8),
                        _ => false,
                    };
                    if !depth_ok || payload[10] != 0 || payload[11] != 0 || payload[12] > 1 {
                        return Err(invalid("IMAGE_FORMAT"));
                    }
                    dimensions = Some((width, height));
                }
                b"PLTE"
                    if dimensions.is_some()
                        && !data
                        && !palette
                        && size > 0
                        && size <= 768
                        && size.is_multiple_of(3) =>
                {
                    palette = true
                }
                b"IDAT" if dimensions.is_some() && !ended_data && size > 0 => data = true,
                b"IEND" if size == 0 && data && end == bytes.len() => {
                    return dimensions.ok_or_else(|| invalid("IMAGE_FORMAT"));
                }
                _ if dimensions.is_some() && kind[0].is_ascii_lowercase() => {
                    ended_data |= data;
                }
                _ => return Err(invalid("IMAGE_FORMAT")),
            }
            offset = end;
        }
        Err(invalid("IMAGE_FORMAT"))
    }
}

/// Host-declared size support for one model and one image action. A missing
/// declaration is never interpreted as unrestricted provider support.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ImageSizePolicy {
    /// The endpoint has no size option (for example, native Gemini images).
    Unsized,
    /// Exact strings accepted by the endpoint. `auto` also permits omission.
    Values { sizes: Vec<String>, auto: bool },
    /// Bounds declared by the host for an endpoint with custom dimensions.
    Dimensions {
        multiple: u32,
        min_pixels: u64,
        max_pixels: u64,
        max_edge: u32,
        max_aspect_ratio: u32,
        auto: bool,
    },
}
impl ImageSizePolicy {
    pub fn validate_configuration(&self) -> Result<()> {
        match self {
            Self::Unsized => Ok(()),
            Self::Values { sizes, .. } => {
                let unique: std::collections::BTreeSet<_> = sizes.iter().collect();
                if sizes.is_empty()
                    || sizes.len() > 12
                    || unique.len() != sizes.len()
                    || sizes
                        .iter()
                        .any(|s| s.len() > 16 || parse_size(s).is_none())
                {
                    Err(invalid("IMAGE_SIZE_POLICY_CONFIGURATION"))
                } else {
                    Ok(())
                }
            }
            Self::Dimensions {
                multiple,
                min_pixels,
                max_pixels,
                max_edge,
                max_aspect_ratio,
                ..
            } => {
                if *multiple == 0
                    || *min_pixels == 0
                    || min_pixels > max_pixels
                    || *max_edge == 0
                    || *multiple > *max_edge
                    || *max_aspect_ratio == 0
                    || u64::from(*max_edge) * u64::from(*max_edge) < *min_pixels
                {
                    Err(invalid("IMAGE_SIZE_POLICY_CONFIGURATION"))
                } else {
                    Ok(())
                }
            }
        }
    }
    pub fn validate_size(&self, size: Option<&str>) -> Result<()> {
        self.validate_configuration()?;
        let guide = self.guide();
        match (self, size) {
            (Self::Unsized, None) => Ok(()),
            (
                Self::Values { auto: true, .. } | Self::Dimensions { auto: true, .. },
                None | Some("auto"),
            ) => Ok(()),
            (Self::Values { sizes, .. }, Some(s)) if sizes.iter().any(|allowed| allowed == s) => {
                Ok(())
            }
            (
                Self::Dimensions {
                    multiple,
                    min_pixels,
                    max_pixels,
                    max_edge,
                    max_aspect_ratio,
                    ..
                },
                Some(s),
            ) => {
                let valid = parse_size(s).is_some_and(|(w, h)| {
                    let pixels = u64::from(w) * u64::from(h);
                    w % multiple == 0
                        && h % multiple == 0
                        && w <= *max_edge
                        && h <= *max_edge
                        && pixels >= *min_pixels
                        && pixels <= *max_pixels
                        && u64::from(w.max(h)) <= u64::from(w.min(h)) * u64::from(*max_aspect_ratio)
                });
                if valid {
                    Ok(())
                } else {
                    Err(Error::InvalidToolInput {
                        path: "/size".into(),
                        hint: guide,
                    })
                }
            }
            _ => Err(Error::InvalidToolInput {
                path: "/size".into(),
                hint: guide,
            }),
        }
    }
    pub fn schema(&self) -> Value {
        match self {
            Self::Unsized => {
                json!({"type":"null","description":"Omit size; this endpoint does not accept a size option."})
            }
            Self::Values { sizes, auto } => {
                let mut choices = sizes.iter().map(|s| json!(s)).collect::<Vec<_>>();
                if *auto {
                    choices.push(json!("auto"));
                    choices.push(Value::Null);
                }
                json!({"enum":choices,"description":self.guide()})
            }
            Self::Dimensions { auto, .. } => {
                // JSON Schema cannot express the area and aspect bound. The tool
                // gives the model the full rule and preflight enforces it.
                json!({"type":if *auto {json!(["string","null"])} else {json!("string")},"pattern":if *auto {"^(auto|[1-9][0-9]*x[1-9][0-9]*)$"} else {"^[1-9][0-9]*x[1-9][0-9]*$"},"description":self.guide()})
            }
        }
    }
    fn allows_omission(&self) -> bool {
        matches!(
            self,
            Self::Unsized | Self::Values { auto: true, .. } | Self::Dimensions { auto: true, .. }
        )
    }
    fn guide(&self) -> String {
        match self {
            Self::Unsized => "omit size".into(),
            Self::Values { sizes, auto } => format!(
                "use {}{}",
                sizes.join(", "),
                if *auto { ", auto, or omit size" } else { "" }
            ),
            Self::Dimensions {
                multiple,
                min_pixels,
                max_pixels,
                max_edge,
                max_aspect_ratio,
                auto,
            } => format!(
                "use WIDTHxHEIGHT (multiples of {multiple}; {min_pixels}..={max_pixels} pixels; edge <= {max_edge}; aspect <= {max_aspect_ratio}:1){}",
                if *auto { ", auto, or omit size" } else { "" }
            ),
        }
    }
}
fn parse_size(size: &str) -> Option<(u32, u32)> {
    let (w, h) = size.split_once('x')?;
    let (width, height) = (w.parse::<u32>().ok()?, h.parse::<u32>().ok()?);
    (width > 0 && height > 0 && w == width.to_string() && h == height.to_string())
        .then_some((width, height))
}
/// Ephemeral transport payload, never serialized into checkpoints or operation input.
#[derive(Clone)]
pub struct ResolvedImage {
    reference: ImageReference,
    mime_type: String,
    data_base64: Arc<String>,
    raster_dimensions: Option<(u32, u32)>,
    reservation: MemoryReservation,
}
impl std::fmt::Debug for ResolvedImage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ResolvedImage")
            .field("reference", &self.reference)
            .finish_non_exhaustive()
    }
}
impl ResolvedImage {
    pub fn validate(&self, limits: &ImageLimits) -> Result<()> {
        limits.decode(&self.mime_type, &self.data_base64)?;
        Ok(())
    }
    pub fn reference(&self) -> &ImageReference {
        &self.reference
    }
    pub fn mime_type(&self) -> &str {
        &self.mime_type
    }
    /// Dimensions established by raster container validation during preparation.
    pub fn raster_dimensions(&self) -> Option<(u32, u32)> {
        self.raster_dimensions
    }

    pub fn data_base64(&self) -> &str {
        &self.data_base64
    }
}
/// No mutable dereference or attachment setter: sizing and sending share this request.
#[derive(Clone, Debug)]
pub struct PreparedModelRequest {
    request: ModelRequest,
    images: Vec<ResolvedImage>,
    attachments: Vec<crate::attachments::ResolvedAttachment>,
    reservation: Option<MemoryReservation>,
}
impl Deref for PreparedModelRequest {
    type Target = ModelRequest;
    fn deref(&self) -> &ModelRequest {
        &self.request
    }
}
impl PreparedModelRequest {
    /// Lookup reconstruction deliberately has no payload. Never silently omit
    /// declared local inputs when such a request is passed to invoke or sizing.
    pub fn validate_for_send(&self) -> Result<()> {
        if self.request.images.len() != self.images.len()
            || self
                .request
                .images
                .iter()
                .zip(&self.images)
                .any(|(reference, image)| reference != image.reference())
            || self
                .request
                .attachments
                .iter()
                .filter(|a| matches!(a, crate::attachments::Attachment::Stored(_)))
                .count()
                != self.attachments.len()
        {
            return Err(Error::Invalid("MODEL_INPUT_NOT_PREPARED".into()));
        }
        Ok(())
    }
    /// Reconstruct identity for result lookup only, without acquiring original data.
    /// ModelPort::lookup must authorize the references before returning any result.
    pub fn for_lookup(request: ModelRequest) -> Result<Self> {
        for input in &request.attachments {
            input.validate()?;
        }
        Ok(Self {
            request,
            images: vec![],
            attachments: vec![],
            reservation: None,
        })
    }
    pub fn text(request: ModelRequest) -> Result<Self> {
        if !request.images.is_empty() {
            return Err(Error::Unsupported("image_input".into()));
        }
        for input in &request.attachments {
            input.validate()?;
            if matches!(input, crate::attachments::Attachment::Stored(_)) {
                return Err(Error::Unsupported(
                    "stored_attachment_requires_preparation".into(),
                ));
            }
        }
        Ok(Self {
            request,
            images: vec![],
            attachments: vec![],
            reservation: None,
        })
    }
    pub fn request(&self) -> &ModelRequest {
        &self.request
    }
    pub fn attachments(&self) -> &[crate::attachments::Attachment] {
        &self.request.attachments
    }
    pub fn prepared_attachments(&self) -> &[crate::attachments::ResolvedAttachment] {
        &self.attachments
    }
    pub fn resolved_images(&self) -> &[ResolvedImage] {
        &self.images
    }
    /// Covers prepared media, including the standard adapter's send workspace.
    pub fn preparation_reservation(&self) -> Option<&MemoryReservation> {
        self.reservation.as_ref()
    }
    pub(crate) fn with_saved_request(mut self, request: ModelRequest) -> Result<Self> {
        if self.request != request {
            return Err(Error::Conflict);
        }
        self.request = request;
        Ok(self)
    }

    pub fn with_max_output(mut self, cap: u64) -> Self {
        self.request.max_output = cap;
        self
    }
}
#[derive(Default)]
struct PreparationPeak {
    retained: usize,
    preparing: usize,
    wire: usize,
    validation: usize,
}

fn add_weight(a: usize, b: usize) -> Result<usize> {
    a.checked_add(b).ok_or(Error::RequestByteLimit)
}

impl PreparationPeak {
    fn add(&mut self, length: usize, reading: usize, image_mime: Option<&str>) -> Result<()> {
        let encoded = length
            .div_ceil(3)
            .checked_mul(4)
            .ok_or(Error::RequestByteLimit)?;
        let retained = if image_mime.is_some() {
            encoded
        } else {
            length
        };
        let mut working = reading;
        if let Some(mime) = image_mime {
            let validation = if mime == "image/svg+xml" {
                // The XML reader keeps namespace declarations and open tags
                // while inspecting the source.
                length
                    .checked_mul(8)
                    .and_then(|weight| weight.checked_add(1024))
                    .ok_or(Error::RequestByteLimit)?
            } else {
                length
            };
            self.validation = self.validation.max(validation);
            working = working.max(validation).max(add_weight(length, encoded)?);
        }
        self.preparing = self.preparing.max(add_weight(self.retained, working)?);
        self.retained = add_weight(self.retained, retained)?;
        self.wire = add_weight(self.wire, encoded)?;
        Ok(())
    }

    fn weight(&self, wire_copies: usize, external: usize) -> Result<usize> {
        let wire = self
            .wire
            .checked_mul(wire_copies)
            .ok_or(Error::RequestByteLimit)?;
        // Model adapters validate images before writing the wire body. Image
        // adapters can keep the JSON value and serialization live together.
        let sending = add_weight(
            self.retained,
            add_weight(external, wire.max(self.validation))?,
        )?;
        Ok(self.preparing.max(sending))
    }
}

pub struct ImageResolver<S, P> {
    pub store: S,
    pub policy: P,
    pub accesses: Vec<Access>,
    pub limits: ImageLimits,
}
impl<S: StandardToolStore, P: Policy> ImageResolver<S, P> {
    /// Validate current grants via metadata without acquiring file content.
    pub async fn authorize_current(
        &self,
        run: &RunRecord,
        reference: &ImageReference,
        permission: &str,
    ) -> Result<()> {
        let access = self.authorize(run, reference, permission)?;
        self.store.snapshot(access).await?;
        Ok(())
    }
    pub fn authorize(
        &self,
        run: &RunRecord,
        reference: &ImageReference,
        permission: &str,
    ) -> Result<&Access> {
        if let ImageReference::Workspace {
            file, mime_type, ..
        } = reference
            && file
                .media_type
                .as_ref()
                .is_some_and(|stored| stored != mime_type)
        {
            return Err(Error::Conflict);
        }
        self.policy
            .authorize(run, &reference.policy_target(), permission)?;
        if let ImageReference::PdfSelection { source, .. } = reference {
            self.policy
                .authorize(run, &source.reference().policy_target(), permission)?;
        }
        self.accesses
            .iter()
            .find(|a| a.actor().owner == run.handle && a.namespace() == reference.namespace())
            .ok_or(Error::PermissionDenied)
    }
    fn image_cap(&self, reference: &ImageReference) -> usize {
        if reference.mime() == "image/svg+xml" {
            self.limits.max_svg_bytes
        } else {
            self.limits.max_image_bytes
        }
    }

    fn image_peak<'a>(
        &self,
        references: impl IntoIterator<Item = &'a ImageReference>,
    ) -> Result<PreparationPeak> {
        self.limits.validate()?;
        let mut peak = PreparationPeak::default();
        for (index, reference) in references.into_iter().enumerate() {
            if index >= self.limits.max_images {
                return Err(invalid("IMAGE_COUNT_LIMIT"));
            }
            let reading = self.reference_weight(reference, self.image_cap(reference))?;
            let length = usize::try_from(reference.bytes()).map_err(|_| Error::RequestByteLimit)?;
            peak.add(length, reading, Some(reference.mime()))?;
        }
        Ok(peak)
    }

    async fn reserve(&self, weight: usize) -> Result<Option<MemoryReservation>> {
        if weight == 0 {
            return Ok(None);
        }
        self.store
            .preparation_budget()
            .reserve_bytes(weight)
            .await
            .map(Some)
    }

    pub async fn resolve(
        &self,
        run: &RunRecord,
        references: &[ImageReference],
    ) -> Result<Vec<ResolvedImage>> {
        let peak = self.image_peak(references)?;
        let reservation = self.reserve(peak.weight(1, 0)?).await?;
        self.resolve_reserved(run, references, reservation.as_ref())
            .await
    }

    async fn resolve_reserved(
        &self,
        run: &RunRecord,
        references: &[ImageReference],
        reservation: Option<&MemoryReservation>,
    ) -> Result<Vec<ResolvedImage>> {
        let mut images = Vec::with_capacity(references.len());
        for reference in references {
            let bytes = self
                .read_reference_reserved(
                    run,
                    reference,
                    "image.resolve",
                    self.image_cap(reference),
                    reservation.ok_or(Error::Conflict)?.clone(),
                )
                .await?;
            let (bytes, reservation) = bytes.into_parts();
            let limits = self.limits.clone();
            let mime_type: String = reference.mime().into();
            let mime = mime_type.clone();
            let (reservation, inspected) = reservation
                .run_blocking(move || {
                    let dimensions = if mime == "image/svg+xml" {
                        limits.inspect_payload(&mime, &bytes)?;
                        None
                    } else {
                        Some(limits.inspect(&mime, &bytes)?)
                    };
                    Ok::<_, Error>((STANDARD.encode(bytes), dimensions))
                })
                .await;
            let (encoded, raster_dimensions) = inspected?;
            images.push(ResolvedImage {
                reference: reference.clone(),
                mime_type,
                data_base64: Arc::new(encoded),
                raster_dimensions,
                reservation,
            });
        }
        Ok(images)
    }
    /// Byte weight for reading a pinned reference, including source verification
    /// and any PDF reconstruction. Callers preparing several inputs can include
    /// this weight in a single reservation.
    pub fn reference_weight(&self, reference: &ImageReference, max_bytes: usize) -> Result<usize> {
        let length = usize::try_from(reference.bytes()).map_err(|_| Error::RequestByteLimit)?;
        if length == 0 || length > max_bytes {
            return Err(invalid("ATTACHMENT_BYTES_LIMIT"));
        }
        let chunk = self.store.policy().max_read;
        if let ImageReference::PdfSelection { source, .. } = reference {
            let source_bytes = source.reference().bytes();
            let transform = crate::document_view::pdf_weight(source_bytes)?
                .get()
                .checked_add(length.checked_mul(2).ok_or(Error::RequestByteLimit)?)
                .ok_or(Error::RequestByteLimit)?;
            return Ok(transform.max(self.store.body_read_peak_bytes(source_bytes, chunk)?));
        }
        self.store.body_read_peak_bytes(reference.bytes(), chunk)
    }

    pub async fn read_reference(
        &self,
        run: &RunRecord,
        reference: &ImageReference,
        permission: &str,
        max_bytes: usize,
    ) -> Result<preparation::PreparedBytes> {
        self.authorize(run, reference, permission)?;
        let weight = self.reference_weight(reference, max_bytes)?;
        let reservation = self
            .store
            .preparation_budget()
            .reserve_bytes(weight)
            .await?;
        self.read_reference_reserved(run, reference, permission, max_bytes, reservation)
            .await
    }

    /// Read with a reservation from this store's preparation budget. Include
    /// at least the reference weight plus any other concurrently live data.
    pub async fn read_reference_reserved(
        &self,
        run: &RunRecord,
        reference: &ImageReference,
        permission: &str,
        max_bytes: usize,
        reservation: preparation::MemoryReservation,
    ) -> Result<preparation::PreparedBytes> {
        let access = self.authorize(run, reference, permission)?;
        let budget = self.store.preparation_budget();
        budget.check_reservation(&reservation, self.reference_weight(reference, max_bytes)?)?;
        let chunk = self.store.policy().max_read;
        match reference {
            ImageReference::Artifact(artifact) => {
                self.store
                    .read_artifact_body(access, artifact, chunk, max_bytes, Some(reservation))
                    .await
            }
            ImageReference::Workspace { file, .. } => {
                self.store
                    .read_workspace_body_reserved(access, file, chunk, max_bytes, Some(reservation))
                    .await
            }
            ImageReference::PdfSelection { source, pages, .. } => {
                let original = match source {
                    PdfSelectionSource::Workspace { file, .. } => {
                        self.store
                            .read_workspace_body_reserved(
                                access,
                                file,
                                chunk,
                                budget.capacity_bytes(),
                                Some(reservation.clone()),
                            )
                            .await?
                    }
                    PdfSelectionSource::Artifact(artifact) => {
                        self.store
                            .read_artifact_body(
                                access,
                                artifact,
                                chunk,
                                budget.capacity_bytes(),
                                Some(reservation.clone()),
                            )
                            .await?
                    }
                };
                let pages = pages.clone();
                let length = reference.bytes() as usize;
                let selection_limit = original.len().max(length);
                let expected_hash = reference.hash().to_owned();
                let (reservation, selected) = reservation
                    .run_blocking(move || {
                        let bytes = crate::document_view::select_pdf(
                            &original,
                            Some(&pages),
                            u32::MAX,
                            selection_limit,
                        )?
                        .1
                        .ok_or(Error::Storage)?;
                        if bytes.len() != length || content_digest(&bytes) != expected_hash {
                            return Err(Error::Conflict);
                        }
                        Ok(bytes)
                    })
                    .await;
                Ok(preparation::PreparedBytes::new(selected?, reservation))
            }
        }
    }
}
/// Attaches owned storage and Policy to any image-capable model adapter.
pub struct ImageModel<M, S, P, R> {
    pub inner: M,
    pub resolver: ImageResolver<S, P>,
    pub runs: Arc<R>,
}
impl<M: ModelPort, S: StandardToolStore, P: Policy, R: RunStore> ModelPort
    for ImageModel<M, S, P, R>
{
    fn supports_output_schema(&self) -> bool {
        self.inner.supports_output_schema()
    }
    fn pricing_snapshot(&self, model: &str) -> Option<crate::models::PricingSnapshot> {
        self.inner.pricing_snapshot(model)
    }
    fn compaction_limits(&self) -> ModelLimits {
        self.inner.compaction_limits()
    }
    fn limits(&self) -> ModelLimits {
        self.inner.limits()
    }
    fn compaction_input_limit(&self, request: &PreparedModelRequest) -> Option<u64> {
        self.inner.compaction_input_limit(request)
    }
    fn input_upper_bound(&self, r: &PreparedModelRequest) -> Result<u64> {
        self.inner.input_upper_bound(r)
    }
    fn check_input_attachments(
        &self,
        attachments: &[crate::attachments::Attachment],
        images: &[ImageReference],
    ) -> Result<()> {
        self.inner.check_input_attachments(attachments, images)
    }
    fn retry_policy(&self) -> RetryPolicy {
        self.inner.retry_policy()
    }
    fn external_attachment_weight(
        &self,
        input: &crate::attachments::ExternalAttachment,
    ) -> Result<usize> {
        self.inner.external_attachment_weight(input)
    }
    fn recovery(&self) -> Option<(String, u64)> {
        self.inner.recovery()
    }
    fn requires_recovery_preparation(&self) -> bool {
        self.inner.requires_recovery_preparation()
    }
    async fn prepare_recovery(
        &self,
        c: &PreparationContext,
        v: &Value,
    ) -> Result<Option<RecoveryProof>> {
        self.inner.prepare_recovery(c, v).await
    }
    async fn cancel(&self, c: &ToolContext) -> Result<Progress> {
        self.inner.cancel(c).await
    }
    async fn prepare_request(
        &self,
        run: &RunRecord,
        request: ModelRequest,
    ) -> Result<PreparedModelRequest> {
        let mut peak = self.resolver.image_peak(&request.images)?;
        let mut external_weight = 0;
        let attachment_cap = self.resolver.limits.max_request_bytes;
        for input in &request.attachments {
            input.validate()?;
            match input {
                crate::attachments::Attachment::Stored(reference) => {
                    let reading = self.resolver.reference_weight(reference, attachment_cap)?;
                    let length =
                        usize::try_from(reference.bytes()).map_err(|_| Error::RequestByteLimit)?;
                    peak.add(length, reading, None)?;
                }
                crate::attachments::Attachment::External(input) => {
                    external_weight =
                        add_weight(external_weight, self.external_attachment_weight(input)?)?;
                }
            }
        }
        let reservation = self
            .resolver
            .reserve(peak.weight(1, external_weight)?)
            .await?;
        let images = self
            .resolver
            .resolve_reserved(run, &request.images, reservation.as_ref())
            .await?;
        let mut attachments = Vec::new();
        for input in &request.attachments {
            if let crate::attachments::Attachment::Stored(reference) = input {
                let bytes = self
                    .resolver
                    .read_reference_reserved(
                        run,
                        reference,
                        "attachment.resolve",
                        attachment_cap,
                        reservation.as_ref().ok_or(Error::Conflict)?.clone(),
                    )
                    .await?;
                attachments.push(crate::attachments::ResolvedAttachment::bytes_reserved(
                    input.declaration(),
                    bytes,
                ));
            }
        }
        Ok(PreparedModelRequest {
            request,
            images,
            attachments,
            reservation,
        })
    }
    async fn invoke(
        &self,
        c: &ToolContext,
        request: PreparedModelRequest,
    ) -> Result<ExternalResult> {
        request.validate_for_send()?;
        let run = self.runs.get(&c.claim.run).await?;
        for image in request.resolved_images() {
            self.resolver
                .authorize_current(&run, image.reference(), "image.send")
                .await?;
        }
        for input in request.attachments() {
            if let crate::attachments::Attachment::Stored(reference) = input {
                self.resolver
                    .authorize_current(&run, reference, "attachment.send")
                    .await?;
            }
        }
        self.inner.invoke(c, request).await
    }
    async fn lookup(&self, c: &ToolContext, request: PreparedModelRequest) -> Result<Lookup> {
        let run = self.runs.get(&c.claim.run).await?;
        for image in request.resolved_images() {
            self.resolver
                .authorize_current(&run, image.reference(), "image.retrieve")
                .await?;
        }
        for reference in &request.request().images {
            self.resolver
                .authorize_current(&run, reference, "image.retrieve")
                .await?;
        }
        for input in request.attachments() {
            if let crate::attachments::Attachment::Stored(reference) = input {
                self.resolver
                    .authorize_current(&run, reference, "attachment.retrieve")
                    .await?;
            }
        }
        self.inner.lookup(c, request).await
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImageAction {
    Generate,
    Edit,
    MaskEdit,
    SvgGenerate,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RasterGenerate {
    pub prompt: String,
    pub size: Option<String>,
    #[serde(default)]
    pub output_format: ImageOutputFormat,
    pub quality: Option<ImageQuality>,
    pub complexity: Option<ImageComplexity>,
    pub background: Option<ImageBackground>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RasterEdit {
    pub prompt: String,
    pub size: Option<String>,
    #[serde(default)]
    pub output_format: ImageOutputFormat,
    #[serde(default)]
    pub references: Vec<ImageReference>,
    pub mask: Option<ImageReference>,
    pub quality: Option<ImageQuality>,
    pub complexity: Option<ImageComplexity>,
    pub background: Option<ImageBackground>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvgGenerate {
    pub prompt: String,
    pub size: Option<String>,
    #[serde(default)]
    pub output_format: SvgOutputFormat,
    pub quality: Option<ImageQuality>,
    pub complexity: Option<ImageComplexity>,
    pub background: Option<ImageBackground>,
    pub svg: Option<SvgAuthorOptions>,
}
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SvgOutputFormat {
    #[default]
    Svg,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvgAuthorOptions {
    pub model: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<SvgReasoning>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SvgReasoning {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<SvgReasoningEffort>,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SvgReasoningEffort {
    None,
    Minimal,
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageQuality {
    Auto,
    Low,
    Medium,
    High,
}
#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageComplexity {
    Low,
    Medium,
    High,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageBackground {
    Auto,
    Opaque,
    Transparent,
}

// Common prepared data is private; each public input schema is closed independently.
#[derive(Clone, Debug)]
struct ImageRequest {
    prompt: String,
    size: Option<String>,
    output_format: Option<ImageOutputFormat>,
    references: Vec<ImageReference>,
    mask: Option<ImageReference>,
    quality: Option<ImageQuality>,
    complexity: Option<ImageComplexity>,
    background: Option<ImageBackground>,
    svg: Option<SvgAuthorOptions>,
}
impl ImageRequest {
    fn parse(action: ImageAction, input: Value) -> Result<Self> {
        let bad = |_: serde_json::Error| {
            invalid("IMAGE_REQUEST: use fields and values in the selected action schema")
        };
        Ok(match action {
            ImageAction::Generate => {
                let r: RasterGenerate = serde_json::from_value(input).map_err(bad)?;
                Self {
                    prompt: r.prompt,
                    size: r.size,
                    output_format: Some(r.output_format),
                    references: vec![],
                    mask: None,
                    quality: r.quality,
                    complexity: r.complexity,
                    background: r.background,
                    svg: None,
                }
            }
            ImageAction::Edit | ImageAction::MaskEdit => {
                let r: RasterEdit = serde_json::from_value(input).map_err(bad)?;
                Self {
                    prompt: r.prompt,
                    size: r.size,
                    output_format: Some(r.output_format),
                    references: r.references,
                    mask: r.mask,
                    quality: r.quality,
                    complexity: r.complexity,
                    background: r.background,
                    svg: None,
                }
            }
            ImageAction::SvgGenerate => {
                let r: SvgGenerate = serde_json::from_value(input).map_err(bad)?;
                Self {
                    prompt: r.prompt,
                    size: r.size,
                    output_format: None,
                    references: vec![],
                    mask: None,
                    quality: r.quality,
                    complexity: r.complexity,
                    background: r.background,
                    svg: r.svg,
                }
            }
        })
    }
}
fn input_schema(action: ImageAction, policy: Option<&ImageSizePolicy>) -> Value {
    let mut properties = json!({
        "prompt":{"type":"string","minLength":1,"maxLength":65536},
        "size":policy.map_or(json!({"not":{}}), ImageSizePolicy::schema),
        "quality":{"enum":[null,"auto","low","medium","high"]},
        "complexity":{"enum":[null,"low","medium","high"]},
        "background":{"enum":[null,"auto","opaque","transparent"]},
        "output_format":{"enum":["png","jpeg","webp"],"default":"png"}
    });
    let mut required = vec!["prompt"];
    if policy.is_some_and(|p| !p.allows_omission()) {
        required.push("size");
    }
    match action {
        ImageAction::Generate => (),
        ImageAction::Edit | ImageAction::MaskEdit => {
            properties["references"] =
                json!({"type":"array","minItems":1,"items":{"type":"object"}});
            required.push("references");
            properties["mask"] = json!({"type":["object","null"]});
        }
        ImageAction::SvgGenerate => {
            properties["output_format"] = json!({"enum":["svg"],"default":"svg"});
            properties["svg"] = json!({"type":["object","null"],"properties":{
                "model":{"type":"string","minLength":1,"maxLength":256},
                "reasoning":{"type":["object","null"],"properties":{"effort":{"enum":[null,"none","minimal","low","medium","high","xhigh","max"]}},"additionalProperties":false}
            },"required":["model"],"additionalProperties":false});
        }
    }
    json!({"type":"object","properties":properties,"required":required,"additionalProperties":false})
}

fn output_references(output: &Value) -> Result<Vec<ImageReference>> {
    let mut refs: Vec<ImageReference> =
        serde_json::from_value(output["image_inputs"].clone()).map_err(|_| Error::Storage)?;
    if let Some(svg) = output.get("svg_outputs") {
        refs.extend(
            serde_json::from_value::<Vec<ImageReference>>(svg.clone())
                .map_err(|_| Error::Storage)?,
        );
    }
    Ok(refs)
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ImageOutputFormat {
    #[default]
    Png,
    Jpeg,
    Webp,
}
impl ImageOutputFormat {
    pub fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
            Self::Webp => "image/webp",
        }
    }
}
#[derive(Clone, Debug)]
pub struct PreparedImageRequest {
    request: ImageRequest,
    images: Vec<ResolvedImage>,
    mask: Option<ResolvedImage>,
    action: ImageAction,
}
impl PreparedImageRequest {
    pub fn prompt(&self) -> &str {
        &self.request.prompt
    }
    pub fn images(&self) -> &[ResolvedImage] {
        &self.images
    }
    pub fn mask(&self) -> Option<&ResolvedImage> {
        self.mask.as_ref()
    }
    /// Covers prepared media, including the standard adapter's send workspace.
    pub fn preparation_reservation(&self) -> Option<&MemoryReservation> {
        self.images
            .first()
            .or(self.mask.as_ref())
            .map(|image| &image.reservation)
    }
    pub fn action(&self) -> ImageAction {
        self.action
    }
    pub fn size(&self) -> Option<&str> {
        self.request.size.as_deref()
    }
    pub fn output_format(&self) -> Option<ImageOutputFormat> {
        self.request.output_format
    }
    pub fn output_mime(&self) -> &'static str {
        self.output_format()
            .map_or("image/svg+xml", ImageOutputFormat::mime_type)
    }
    pub fn quality(&self) -> Option<ImageQuality> {
        self.request.quality
    }
    pub fn complexity(&self) -> Option<ImageComplexity> {
        self.request.complexity
    }
    pub fn background(&self) -> Option<ImageBackground> {
        self.request.background
    }
    pub fn svg(&self) -> Option<&SvgAuthorOptions> {
        self.request.svg.as_ref()
    }
}
#[derive(Clone, Debug)]
pub struct EncodedImage {
    pub mime_type: String,
    pub data_base64: String,
}
#[derive(Clone, Debug)]
#[allow(clippy::large_enum_variant)] // Inline receipt forwarded directly into settlement.
pub enum ImageResponse {
    Received {
        images: Vec<EncodedImage>,
        usage: Usage,
        failure: Option<String>,
        /// A model-safe correction for a failed input, returned after settlement.
        repair_hint: Option<String>,
        retry_after: Option<u64>,
        provider_diagnostic: Option<ProviderDiagnostic>,
    },
    Ambiguous(crate::AmbiguousOutcome),
}
pub trait ImagePort: Send + Sync {
    fn pricing_snapshot(&self) -> Option<crate::models::PricingSnapshot> {
        None
    }

    /// Model/endpoint/limits identity; credentials must never be included.
    fn identity(&self) -> String;
    fn size_policy(&self, _action: ImageAction) -> Option<ImageSizePolicy> {
        None
    }
    fn check(&self, request: &PreparedImageRequest) -> Result<()>;
    fn quote(&self, request: &PreparedImageRequest) -> Result<Amount> {
        self.check(request)?;
        Ok(Amount::default())
    }
    fn invoke(
        &self,
        context: &ToolContext,
        request: PreparedImageRequest,
    ) -> impl std::future::Future<Output = Result<ImageResponse>> + Send;
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageToolConfig {
    pub action: ImageAction,
    pub reserve: Amount,
    /// Per-operation timeout in milliseconds.
    pub timeout: u64,
}
pub struct ImageTool<I, S, P, R, C> {
    pub provider: I,
    pub resolver: ImageResolver<S, P>,
    pub runs: Arc<R>,
    pub clock: C,
    pub output_access: Access,
    pub config: ImageToolConfig,
}
#[derive(Serialize, Deserialize)]
struct Receipt {
    binding: String,
    result: ExternalResult,
}
impl<I: ImagePort, S: StandardToolStore, P: Policy, R: RunStore + OperationStore, C: Clock>
    ImageTool<I, S, P, R, C>
{
    fn name(&self) -> &str {
        match self.config.action {
            ImageAction::Generate => "image.generate",
            ImageAction::SvgGenerate => "svg.generate",
            _ => "image.edit",
        }
    }
    fn binding(&self, c: &ToolContext, input: &Value) -> String {
        digest(&json!([
            c.claim.run,
            c.operation,
            c.attempt,
            input,
            self.provider.identity(),
            self.config,
            self.resolver.limits,
            self.output_access.namespace()
        ]))
    }
    async fn bound(&self, c: &ToolContext) -> Result<RunRecord> {
        if c.claim.run != self.output_access.actor().owner
            || self.output_access.actor() != self.output_access.namespace()
            || c.permission != self.name()
            || c.account_binding != "images"
        {
            return Err(Error::PermissionDenied);
        }
        let run = self.runs.get(&c.claim.run).await?;
        self.resolver
            .policy
            .authorize(&run, self.name(), c.permission.as_str())?;
        Ok(run)
    }
    async fn prepare(&self, run: &RunRecord, input: &Value) -> Result<PreparedImageRequest> {
        let request = ImageRequest::parse(self.config.action, input.clone())?;
        if self.config.action == ImageAction::MaskEdit {
            return Err(Error::Unsupported("mask_edit".into()));
        }
        let policy = self
            .provider
            .size_policy(self.config.action)
            .ok_or_else(|| {
                invalid("IMAGE_SIZE_POLICY_MISSING: configure model/action size capability")
            })?;
        policy.validate_size(request.size.as_deref())?;
        if request.prompt.is_empty() || request.prompt.len() > 65536 || self.config.timeout == 0 {
            return Err(invalid("IMAGE_REQUEST"));
        }
        if request.size.as_ref().is_some_and(|s| s.len() > 128) {
            return Err(invalid("IMAGE_OUTPUT_OPTIONS"));
        }
        self.resolver
            .limits
            .check_output_format(request.output_format)?;
        if request.background == Some(ImageBackground::Transparent)
            && request.output_format == Some(ImageOutputFormat::Jpeg)
        {
            return Err(Error::InvalidToolInput {
                path: "/background".into(),
                hint: "For jpeg, omit background or use auto or opaque.".into(),
            });
        }
        if let Some((width, height)) = request.size.as_deref().and_then(parse_size)
            && self.config.action != ImageAction::SvgGenerate
        {
            self.resolver
                .limits
                .dimensions(width, height)
                .map_err(|_| Error::InvalidToolInput {
                    path: "/size".into(),
                    hint: format!(
                        "use dimensions within {}x{} and {} pixels",
                        self.resolver.limits.max_width,
                        self.resolver.limits.max_height,
                        self.resolver.limits.max_pixels
                    ),
                })?;
        }
        match self.config.action {
            ImageAction::Generate if !request.references.is_empty() || request.mask.is_some() => {
                return Err(invalid("IMAGE_REQUEST"));
            }
            ImageAction::Edit if request.references.is_empty() || request.mask.is_some() => {
                return Err(invalid("IMAGE_REQUEST"));
            }
            _ => (),
        }
        if request
            .references
            .iter()
            .chain(request.mask.iter())
            .any(|r| r.mime() == "image/svg+xml")
        {
            return Err(invalid("SVG_EDIT_INPUT_UNSUPPORTED: use raster references"));
        }
        let peak = self
            .resolver
            .image_peak(request.references.iter().chain(request.mask.iter()))?;
        let reservation = self.resolver.reserve(peak.weight(2, 0)?).await?;
        let images = self
            .resolver
            .resolve_reserved(run, &request.references, reservation.as_ref())
            .await?;
        let mask = self
            .resolver
            .resolve_reserved(run, request.mask.as_slice(), reservation.as_ref())
            .await?
            .pop();
        let prepared = PreparedImageRequest {
            request,
            images,
            mask,
            action: self.config.action,
        };
        self.provider.check(&prepared)?;
        Ok(prepared)
    }
    async fn stored(&self, c: &ToolContext, input: &Value) -> Result<Lookup> {
        let run = self.bound(c).await?;
        let binding = self.binding(c, input);
        self.resolver.policy.authorize(
            &run,
            &format!("image-result:{binding}"),
            "image.retrieve",
        )?;
        let staged = match self
            .resolver
            .store
            .staged(&self.output_access, &format!("image-result-{binding}"))
            .await
        {
            Ok(s) => s,
            Err(Error::NotFound) => {
                let has_usage = self
                    .runs
                    .list_operations(&c.claim.run)
                    .await?
                    .into_iter()
                    .any(|op| {
                        op.id == c.operation
                            && op.request.attempt == c.attempt
                            && op.usage_receipt.is_some()
                    });
                return if has_usage {
                    Err(Error::StorageByteLimit)
                } else {
                    Ok(Lookup::Unknown)
                };
            }
            Err(e) => return Err(e),
        };
        if staged.expires_at <= self.clock.now() {
            return Ok(Lookup::Unknown);
        }
        let StoredBody::Inline(bytes) = staged.body else {
            return Err(Error::Storage);
        };
        let receipt: Receipt = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
        if receipt.binding != binding {
            return Err(Error::Conflict);
        }
        if let ExternalResult::Applied { output, .. } = &receipt.result {
            let refs = output_references(output)?;
            for r in &refs {
                self.resolver.authorize(&run, r, "image.retrieve")?;
            }
            self.resolver.resolve(&run, &refs).await?;
        }
        Ok(Lookup::Found(receipt.result))
    }
}
impl<I: ImagePort, S: StandardToolStore, P: Policy, R: RunStore + OperationStore, C: Clock> Tool
    for ImageTool<I, S, P, R, C>
{
    async fn authorize_result(&self, run: &RunRecord, output: &Value) -> Result<()> {
        let refs = output_references(output)?;
        for reference in &refs {
            self.resolver.authorize(run, reference, "image.retrieve")?;
        }
        self.resolver.resolve(run, &refs).await?;
        Ok(())
    }
    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: self.name().into(),
            version: format!(
                "images-1:{}",
                digest(&json!([
                    self.provider.identity(),
                    self.config,
                    self.resolver.limits,
                    self.output_access.namespace()
                ]))
            ),
            account: "images".into(),
            permission: self.name().into(),
            capability: "image-generation-editing".into(),
            input_schema: input_schema(
                self.config.action,
                self.provider.size_policy(self.config.action).as_ref(),
            ),
            output_schema: json!({"type":"object"}),
            side_effect: true,
            timeout: self.config.timeout,
            max_output_bytes: 65536,
            reserve: self.config.reserve,
            quantities: Default::default(),
            conflict_scope: None,
            retry: RetryPolicy {
                max_attempts: 1,
                backoff: 0,
                max_elapsed: self.config.timeout,
            },
        }
    }
    fn pricing_snapshot(&self) -> Option<crate::models::PricingSnapshot> {
        self.provider.pricing_snapshot()
    }
    async fn quote(&self, run: &RunRecord, input: &Value) -> Result<Amount> {
        let request = self.prepare(run, input).await?;
        let quote = self.provider.quote(&request)?;
        Ok(Amount::new(
            quote.tokens.max(self.config.reserve.tokens),
            quote.micro_usd.max(self.config.reserve.micro_usd),
        ))
    }
    async fn lookup(&self, c: &ToolContext, input: Value) -> Result<Lookup> {
        self.stored(c, &input).await
    }
    async fn invoke(&self, c: &ToolContext, input: Value) -> Result<ExternalResult> {
        let run = self.bound(c).await?;
        if let Lookup::Found(result) = self.stored(c, &input).await? {
            return Ok(result);
        }
        let request = match self.prepare(&run, &input).await {
            Ok(request) => request,
            Err(Error::TransientStorage | Error::Deadline | Error::Pending(_)) => {
                return Ok(ExternalResult::retryable_not_sent());
            }
            Err(error) => return Err(error),
        };
        for image in request.images().iter().chain(request.mask()) {
            self.resolver
                .authorize_current(&run, image.reference(), "image.send")
                .await?;
        }
        self.resolver
            .policy
            .authorize(&run, self.name(), "image.save")?;
        let output_mime = request.output_mime();
        let response = self.provider.invoke(c, request).await?;
        let (images, usage, failure, repair_hint, retry_after, provider_diagnostic) = match response
        {
            ImageResponse::Received {
                images,
                usage,
                failure,
                repair_hint,
                retry_after,
                provider_diagnostic,
            } => (
                images,
                usage,
                failure,
                repair_hint,
                retry_after,
                provider_diagnostic,
            ),
            ImageResponse::Ambiguous(outcome) => return Ok(ExternalResult::Ambiguous(outcome)),
        };
        let not_sent = failure.is_some()
            && images.is_empty()
            && provider_diagnostic.as_ref().is_some_and(|diagnostic| {
                diagnostic.send_certainty == ProviderSendCertainty::DefinitelyNotSent
            });
        let observe_usage = |usage| {
            self.runs
                .observe_usage_receipt(&c.claim, &c.operation, usage, self.clock.now())
        };
        let retry_usage = if not_sent {
            None
        } else {
            // The complete receipt can still carry usage if this fenced write fails.
            match observe_usage(usage.clone()).await {
                Ok(()) | Err(Error::OwnershipLost) => None,
                Err(Error::TransientStorage) => Some(usage.clone()),
                Err(error) => return Err(error),
            }
        };
        let storage_limit = || async {
            // If the body cannot carry the receipt, try to save its accounting evidence.
            if let Some(usage) = &retry_usage {
                match observe_usage(usage.clone()).await {
                    Ok(()) | Err(Error::OwnershipLost) => {}
                    Err(error) => return Err(error),
                }
            }
            Err(Error::StorageByteLimit)
        };
        let binding = self.binding(c, &input);
        let repair_hint = failure.as_ref().and(repair_hint);
        let mut failure = failure;
        let mut references = vec![];
        if images.is_empty() || images.len() > self.resolver.limits.max_images {
            failure.get_or_insert("IMAGE_COUNT_LIMIT".into());
        }
        if failure.is_none() {
            for (i, image) in images.into_iter().enumerate() {
                if image.mime_type != output_mime {
                    failure = Some("IMAGE_OUTPUT_MIME_MISMATCH".into());
                    break;
                }
                let bytes = match self
                    .resolver
                    .limits
                    .decode(&image.mime_type, &image.data_base64)
                {
                    Ok(b) => b,
                    Err(e) => {
                        failure = Some(e.to_string());
                        break;
                    }
                };
                let saved = async {
                    let current = self.runs.get(&c.claim.run).await?;
                    self.resolver
                        .policy
                        .authorize(&current, self.name(), "image.save")?;
                    let staged = self
                        .resolver
                        .store
                        .stage_named(
                            &self.output_access,
                            ArtifactSpec {
                                id: format!("image-{binding}-{i}"),
                                media_type: image.mime_type,
                                class: DataClass::Intermediate,
                            },
                            &bytes,
                            self.clock.now(),
                        )
                        .await?;
                    self.resolver
                        .store
                        .save(&self.output_access, staged, self.clock.now())
                        .await
                }
                .await;
                match saved {
                    Ok(reference) => references.push(ImageReference::Artifact(reference)),
                    Err(Error::StorageByteLimit) => return storage_limit().await,
                    Err(_) => {
                        failure = Some("IMAGE_SAVE_FAILED".into());
                        break;
                    }
                }
            }
        }
        let result = if let Some(code) = failure {
            ExternalResult::Failed {
                repair_hint,
                physical_evidence: None,
                code,
                usage,
                retry_after,
                provider_diagnostic: provider_diagnostic.clone(),
            }
        } else {
            ExternalResult::Applied {
                physical_evidence: None,
                output: if self.config.action == ImageAction::SvgGenerate {
                    json!({"image_inputs":[],"svg_outputs":references})
                } else {
                    json!({"image_inputs":references})
                },
                usage,
                external_id: None,
            }
        };
        if not_sent {
            return Ok(result);
        }
        let receipt = serde_json::to_vec(&Receipt {
            binding: binding.clone(),
            result: result.clone(),
        })
        .map_err(|_| Error::Storage)?;
        let stored = self
            .resolver
            .store
            .stage_named(
                &self.output_access,
                ArtifactSpec {
                    id: format!("image-result-{binding}"),
                    media_type: "application/json".into(),
                    class: DataClass::Checkpoint,
                },
                &receipt,
                self.clock.now(),
            )
            .await;
        if matches!(stored, Err(Error::StorageByteLimit)) {
            return storage_limit().await;
        }
        if stored.is_err() {
            let usage = match result {
                ExternalResult::Applied { usage, .. } | ExternalResult::Failed { usage, .. } => {
                    usage
                }
                _ => unreachable!("image receipt contains a terminal response"),
            };
            return Ok(ExternalResult::Failed {
                repair_hint: None,
                physical_evidence: None,
                code: "IMAGE_RECEIPT_SAVE_FAILED".into(),
                usage,
                retry_after: None,
                provider_diagnostic,
            });
        }
        Ok(result)
    }
}

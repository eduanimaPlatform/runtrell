// SPDX-License-Identifier: Apache-2.0
use crate::{
    adapter::{Adapter, Wire},
    *,
};
use base64::{Engine, engine::general_purpose::STANDARD};
use bytes::Bytes;
use runtrell::{attachments::*, *};
use serde_json::json;
use std::{
    borrow::Cow,
    collections::{BTreeMap, VecDeque},
    num::NonZeroUsize,
    ops::Range,
    time::{Duration, SystemTime},
};

pub(crate) const RESPONSES_INPUT_KEYS: [&str; 7] = [
    "input",
    "model",
    "parallel_tool_calls",
    "reasoning",
    "text",
    "tools",
    "truncation",
];

const MAX_URL_BYTES: usize = 8192;

pub(crate) struct ResolvedDocuments<'a> {
    pub(crate) attachments: Vec<Cow<'a, ResolvedAttachment>>,
    _reservation: Option<preparation::MemoryReservation>,
}

fn invalid() -> Error {
    Error::Invalid("ATTACHMENT".into())
}
impl Adapter {
    pub(crate) fn check_input_attachments(
        &self,
        attachments: &[Attachment],
        images: &[runtrell::images::ImageReference],
    ) -> Result<()> {
        let limit = || Error::Invalid("MODEL_ATTACHMENT_LIMIT".into());
        let total = attachments
            .iter()
            .try_fold(0u64, |n, a| n.checked_add(a.bytes()).ok_or_else(limit))?;
        if attachments.len() > self.config.document_limits.max_inputs
            || total > self.config.document_limits.max_total_bytes
            || images.len() > self.config.image_limits.max_images
            || images
                .iter()
                .any(|i| i.bytes() > self.config.image_limits.max_image_bytes as u64)
        {
            return Err(limit());
        }
        for attachment in attachments {
            self.document_transports(&attachment.declaration())?;
        }
        if !images.is_empty() && !self.config.capabilities.images.input {
            return Err(Error::Unsupported("image_input".into()));
        }
        if images.iter().any(|i| {
            !self
                .config
                .image_limits
                .allowed_mime
                .iter()
                .any(|mime| mime == i.mime())
        }) {
            return Err(Error::Unsupported("image_input_mime".into()));
        }
        Ok(())
    }
    fn document_transports(&self, input: &ExternalAttachment) -> Result<&DocumentTransports> {
        input.validate()?;
        if self.wire == Wire::Chat {
            return Err(Error::Unsupported("document_input".into()));
        }
        let c = &self.config.capabilities.documents;
        let support = if input.mime_type == "application/pdf" {
            &c.pdf
        } else {
            &c.image
        };
        if !support.url && !support.inline_bytes {
            return Err(Error::Unsupported("document_input".into()));
        }
        Ok(support)
    }
    /// Conservative additional JSON bytes. No resolution or request mutation.
    fn document_bound(&self, request: &PreparedModelRequest) -> Result<usize> {
        let inputs = request.attachments();
        if inputs.is_empty() {
            return Ok(0);
        }
        if self.config.attachment_resolver.is_none()
            && inputs.iter().any(|a| matches!(a, Attachment::External(_)))
        {
            return Err(invalid());
        }
        let mut wire = 0usize;
        for input in inputs {
            let stored = matches!(input, Attachment::Stored(_));
            let input = input.declaration();
            let support = self.document_transports(&input)?;
            let inline = if support.inline_bytes {
                usize::try_from(input.bytes)
                    .map_err(|_| invalid())?
                    .div_ceil(3)
                    .checked_mul(4)
                    .ok_or_else(invalid)?
            } else {
                0
            };
            let url = if support.url && !stored {
                MAX_URL_BYTES * 6
            } else {
                0
            };
            wire = wire
                .checked_add(inline.max(url))
                .and_then(|n| n.checked_add(512))
                .ok_or_else(invalid)?;
        }
        Ok(wire)
    }
    pub(crate) fn check_media_wire_bound(
        &self,
        request: &PreparedModelRequest,
        body: &Value,
    ) -> Result<usize> {
        let mut media_bytes = self.document_bound(request)?;
        for image in &request.images {
            let inline = usize::try_from(image.bytes())
                .map_err(|_| invalid())?
                .div_ceil(3)
                .checked_mul(4)
                .ok_or_else(invalid)?;
            media_bytes = media_bytes
                .checked_add(inline)
                .and_then(|n| n.checked_add(512))
                .ok_or_else(invalid)?;
        }
        serde_json::to_vec(body)
            .map_err(|_| invalid())?
            .len()
            .checked_add(media_bytes)
            .filter(|n| *n <= self.config.max_request_bytes)
            .ok_or(Error::RequestByteLimit)
    }
    pub(crate) fn external_attachment_weight(&self, input: &ExternalAttachment) -> Result<usize> {
        let source_weight = self
            .config
            .attachment_resolver
            .as_ref()
            .ok_or_else(invalid)?
            .preparation_weight(input)?;
        let bytes = usize::try_from(input.bytes).map_err(|_| Error::RequestByteLimit)?;
        input
            .inline_preparation_weight()?
            .checked_add(source_weight.saturating_sub(bytes))
            .ok_or(Error::RequestByteLimit)
    }

    pub(crate) async fn resolve_documents<'a>(
        &self,
        context: &ToolContext,
        request: &'a PreparedModelRequest,
    ) -> Result<ResolvedDocuments<'a>> {
        if request.attachments().is_empty() {
            return Ok(ResolvedDocuments {
                attachments: vec![],
                _reservation: None,
            });
        }
        self.authorize_attachments(context, request)?;
        let mut timeout = Duration::from_millis(self.config.capabilities.limits.timeout);
        if let Some(deadline) = context.deadline {
            let now = SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .map_err(|_| Error::Deadline)?
                .as_millis();
            // `deadline` is Unix milliseconds (Clock epoch).
            let now = u64::try_from(now).map_err(|_| Error::Deadline)?;
            if deadline <= now {
                return Err(Error::Deadline);
            }
            timeout = timeout.min(Duration::from_millis(deadline - now));
        }
        tokio::time::timeout(timeout, async {
            let weight = request
                .attachments()
                .iter()
                .try_fold(0usize, |sum, input| {
                    let Attachment::External(input) = input else {
                        return Ok(sum);
                    };
                    sum.checked_add(self.external_attachment_weight(input)?)
                        .ok_or(Error::RequestByteLimit)
                })?;
            let reservation = match (NonZeroUsize::new(weight), request.preparation_reservation()) {
                (None, _) => None,
                (Some(weight), Some(reservation)) => {
                    if reservation.weight_bytes() < weight.get() {
                        return Err(Error::RequestByteLimit);
                    }
                    Some(reservation.clone())
                }
                (Some(weight), None) => Some(
                    self.preparation_budget
                        .reserve_memory(weight)
                        .await
                        .map_err(|_| Error::RequestByteLimit)?,
                ),
            };
            let mut resolved = Vec::new();
            let mut stored = request.prepared_attachments().iter();
            for attachment in request.attachments() {
                let input = attachment.declaration();
                let result = match attachment {
                    Attachment::External(_) => Cow::Owned(
                        self.config
                            .attachment_resolver
                            .as_ref()
                            .ok_or_else(invalid)?
                            .resolve(
                                context,
                                &self.config.endpoint,
                                &input,
                                reservation.as_ref().ok_or_else(invalid)?.clone(),
                            )
                            .await
                            .map_err(|_| Error::Invalid("ATTACHMENT_RESOLUTION".into()))?,
                    ),
                    Attachment::Stored(_) => Cow::Borrowed(stored.next().ok_or_else(invalid)?),
                };
                result.validate(&input)?;
                let support = self.document_transports(&input)?;
                match result.data() {
                    AttachmentData::Bytes(_) if !support.inline_bytes => {
                        return Err(Error::Unsupported("document_inline".into()));
                    }
                    AttachmentData::Url(_) if !support.url => {
                        return Err(Error::Unsupported("document_url".into()));
                    }
                    AttachmentData::Url(url) => {
                        let parsed = reqwest::Url::parse(url).map_err(|_| invalid())?;
                        if url.len() > MAX_URL_BYTES
                            || parsed.scheme() != "https"
                            || parsed.host_str().is_none()
                            || !parsed.username().is_empty()
                            || parsed.password().is_some()
                            || parsed.fragment().is_some()
                        {
                            return Err(invalid());
                        }
                    }
                    _ => (),
                }
                resolved.push(result);
            }
            Ok(ResolvedDocuments {
                attachments: resolved,
                _reservation: reservation,
            })
        })
        .await
        .map_err(|_| Error::Deadline)?
    }
    pub(crate) fn authorize_attachments(
        &self,
        context: &ToolContext,
        request: &PreparedModelRequest,
    ) -> Result<()> {
        for input in request.attachments() {
            if let Attachment::External(input) = input {
                self.config
                    .attachment_resolver
                    .as_ref()
                    .ok_or_else(invalid)?
                    .authorize(context, &self.config.endpoint, input)
                    .map_err(|_| Error::PermissionDenied)?;
            }
        }
        Ok(())
    }
    pub(crate) fn media_item(&self, group: &[MediaInput]) -> Value {
        let parts = vec![Value::Null; group.len()];
        match self.wire {
            Wire::Responses | Wire::Chat => json!({"role":"user","content":parts}),
            Wire::GenerateContent => json!({"role":"user","parts":parts}),
        }
    }
}

pub(crate) type MediaGroups = BTreeMap<usize, Vec<MediaInput>>;

pub(crate) struct WireMedia<'a> {
    pub(crate) request: &'a PreparedModelRequest,
    pub(crate) attachments: &'a [Cow<'a, ResolvedAttachment>],
    pub(crate) groups: &'a MediaGroups,
    pub(crate) limits: &'a ImageLimits,
}

pub(crate) struct EncodedBody<'a> {
    json: Bytes,
    attachments: &'a [Cow<'a, ResolvedAttachment>],
    suffix: Option<Bytes>,
    attachment_spans: Vec<Option<Range<usize>>>,
}

impl<'a> EncodedBody<'a> {
    pub(crate) fn encode(
        body: &Value,
        count_input: bool,
        wire: Wire,
        capacity: usize,
        media: Option<&WireMedia<'a>>,
    ) -> Result<Self> {
        if let Some(media) = media {
            media.validate_images()?;
        }
        let mut out = Vec::with_capacity(capacity);
        let mut attachment_spans = vec![None; media.map_or(0, |media| media.attachments.len())];
        let messages_key = match wire {
            Wire::Responses => "input",
            Wire::GenerateContent => "contents",
            Wire::Chat => "messages",
        };
        let fields = body.as_object().ok_or_else(invalid)?;
        let in_count = |key: &str| RESPONSES_INPUT_KEYS.contains(&key);
        out.push(b'{');
        for (index, (key, field)) in fields
            .iter()
            .filter(|(key, _)| !count_input || in_count(key))
            .enumerate()
        {
            comma(&mut out, index);
            write_json(&mut out, key)?;
            out.push(b':');
            match media.filter(|media| key == messages_key && !media.groups.is_empty()) {
                Some(media) => {
                    media.write_messages(&mut out, wire, field, &mut attachment_spans)?
                }
                None => write_json(&mut out, field)?,
            }
        }
        out.push(b'}');

        // Responses input counting consumes a complete JSON object. Inference
        // reuses that object up to its closing brace and appends the send fields.
        let mut suffix = Vec::new();
        if count_input {
            let has_count_fields = out.len() > 2;
            for (index, (key, field)) in fields.iter().filter(|(key, _)| !in_count(key)).enumerate()
            {
                if has_count_fields || index != 0 {
                    suffix.push(b',');
                }
                write_json(&mut suffix, key)?;
                suffix.push(b':');
                write_json(&mut suffix, field)?;
            }
        }
        let suffix = if suffix.is_empty() {
            None
        } else {
            suffix.push(b'}');
            Some(suffix.into())
        };
        Ok(Self {
            json: out.into(),
            attachments: media.map_or(&[], |media| media.attachments),
            suffix,
            attachment_spans,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.json.len() + self.suffix.as_ref().map_or(0, |suffix| suffix.len() - 1)
    }

    pub(crate) fn count_body(&self) -> Bytes {
        self.json.clone()
    }

    pub(crate) fn take_send_frames(&mut self) -> VecDeque<Bytes> {
        let json = if self.attachment_spans.iter().any(Option::is_some) {
            self.json.clone()
        } else {
            std::mem::take(&mut self.json)
        };
        match self.suffix.take() {
            Some(suffix) => VecDeque::from([json.slice(..json.len() - 1), suffix]),
            None => VecDeque::from([json]),
        }
    }

    /// Redact attachment locators and payloads even in opaque continuation state.
    pub(crate) fn redact_echoes(&self, value: &mut Value) {
        let mut secrets = Vec::new();
        for (input, span) in self.attachments.iter().zip(&self.attachment_spans) {
            match input.data() {
                AttachmentData::Url(url) => secrets.push(Cow::Borrowed(url.as_str())),
                AttachmentData::Bytes(bytes) => {
                    let encoded = match span {
                        Some(span) => Cow::Borrowed(
                            std::str::from_utf8(&self.json[span.clone()]).expect("base64 is ASCII"),
                        ),
                        // Keep redaction for resolved attachments that did not get a wire slot.
                        None => Cow::Owned(STANDARD.encode(bytes)),
                    };
                    secrets.push(encoded);
                    if let Ok(text) = std::str::from_utf8(bytes) {
                        secrets.push(Cow::Borrowed(text));
                    }
                }
            }
        }
        if !secrets.is_empty() {
            redact(value, &secrets);
        }
    }
}

impl WireMedia<'_> {
    fn validate_images(&self) -> Result<()> {
        for input in self.groups.values().flatten() {
            if let MediaInput::Image(index) = *input {
                self.request
                    .resolved_images()
                    .get(index)
                    .ok_or_else(invalid)?
                    .validate(self.limits)?;
            }
        }
        Ok(())
    }

    fn write_messages(
        &self,
        out: &mut Vec<u8>,
        wire: Wire,
        field: &Value,
        spans: &mut [Option<Range<usize>>],
    ) -> Result<()> {
        out.push(b'[');
        for (index, item) in field.as_array().ok_or_else(invalid)?.iter().enumerate() {
            comma(out, index);
            let Some(group) = self.groups.get(&index) else {
                write_json(out, item)?;
                continue;
            };
            out.extend_from_slice(match wire {
                Wire::GenerateContent => br#"{"parts":["#,
                _ => br#"{"content":["#,
            });
            for (index, input) in group.iter().enumerate() {
                comma(out, index);
                self.write_part(out, wire, *input, spans)?;
            }
            out.extend_from_slice(br#"],"role":"user"}"#);
        }
        out.push(b']');
        Ok(())
    }

    fn write_part(
        &self,
        out: &mut Vec<u8>,
        wire: Wire,
        input: MediaInput,
        spans: &mut [Option<Range<usize>>],
    ) -> Result<()> {
        let index = match input {
            MediaInput::Image(index) => {
                let image = self
                    .request
                    .resolved_images()
                    .get(index)
                    .ok_or_else(invalid)?;
                start_inline(out, wire, image.mime_type());
                out.extend_from_slice(image.data_base64().as_bytes());
                return end_inline(out, wire, image.mime_type());
            }
            MediaInput::Attachment(index) => index,
        };
        let mime = self.request.attachments()[index].declaration().mime_type;
        match self.attachments.get(index).ok_or_else(invalid)?.data() {
            AttachmentData::Bytes(bytes) => {
                start_inline(out, wire, &mime);
                let start = out.len();
                out.resize(start + bytes.len().div_ceil(3) * 4, 0);
                STANDARD
                    .encode_slice(bytes, &mut out[start..])
                    .map_err(|_| invalid())?;
                spans[index] = Some(start..out.len());
                end_inline(out, wire, &mime)?;
            }
            AttachmentData::Url(url) => {
                let part = match wire {
                    Wire::Responses if mime == "application/pdf" => {
                        json!({"type":"input_file","file_url":url})
                    }
                    Wire::Responses => json!({"type":"input_image","image_url":url}),
                    Wire::GenerateContent => json!({"fileData":{"mimeType":mime,"fileUri":url}}),
                    Wire::Chat => return Err(invalid()),
                };
                write_json(out, &part)?;
            }
        }
        Ok(())
    }
}

fn comma(out: &mut Vec<u8>, index: usize) {
    if index != 0 {
        out.push(b',');
    }
}

fn write_json<T: serde::Serialize + ?Sized>(out: &mut Vec<u8>, value: &T) -> Result<()> {
    serde_json::to_writer(out, value).map_err(|_| invalid())
}

// The validated MIME types and standard base64 alphabet are JSON-safe ASCII.
fn start_inline(out: &mut Vec<u8>, wire: Wire, mime: &str) {
    out.extend_from_slice(match wire {
        Wire::Responses if mime == "application/pdf" => br#"{"file_data":"data:"#,
        Wire::Responses => br#"{"image_url":"data:"#,
        Wire::Chat => br#"{"image_url":{"url":"data:"#,
        Wire::GenerateContent => br#"{"inlineData":{"data":""#,
    });
    if wire != Wire::GenerateContent {
        out.extend_from_slice(mime.as_bytes());
        out.extend_from_slice(b";base64,");
    }
}

fn end_inline(out: &mut Vec<u8>, wire: Wire, mime: &str) -> Result<()> {
    let tail: &[u8] = match wire {
        Wire::Responses if mime == "application/pdf" => {
            br#"","filename":"document.pdf","type":"input_file"}"#
        }
        Wire::Responses => br#"","type":"input_image"}"#,
        Wire::Chat => br#""},"type":"image_url"}"#,
        Wire::GenerateContent => {
            out.extend_from_slice(br#"","mimeType":"#);
            write_json(out, mime)?;
            b"}}"
        }
    };
    out.extend_from_slice(tail);
    Ok(())
}

fn redact(value: &mut Value, secrets: &[Cow<'_, str>]) {
    let clean = |s: &mut String| {
        for secret in secrets.iter().filter(|s| !s.is_empty()) {
            if secret.len() <= s.len() && s.contains(secret.as_ref()) {
                *s = s.replace(secret.as_ref(), "[REDACTED]");
            }
        }
    };
    match value {
        Value::String(s) => clean(s),
        Value::Array(items) => {
            for item in items {
                redact(item, secrets);
            }
        }
        Value::Object(items) => {
            *items = std::mem::take(items)
                .into_iter()
                .map(|(mut key, mut value)| {
                    redact(&mut value, secrets);
                    clean(&mut key);
                    (key, value)
                })
                .collect();
        }
        _ => (),
    }
}

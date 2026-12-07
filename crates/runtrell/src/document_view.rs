// SPDX-License-Identifier: Apache-2.0
//! Optional page inspection/selection. Original data is never returned as tool JSON.
use crate::{attachments::*, data::*, images::*, *};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{num::NonZeroUsize, sync::Arc, time::Duration};

// Keep visible annotations and their appearance resources. Form field trees
// are restricted to widgets on selected pages so discarded pages cannot leak
// through AcroForm/Kids/Parent references.
fn selected_form_field(
    doc: &mut lopdf::Document,
    field: &lopdf::Object,
    selected: &std::collections::BTreeSet<lopdf::ObjectId>,
    depth: usize,
) -> Result<Option<lopdf::Object>> {
    if depth > 64 {
        return Err(Error::Invalid("DOCUMENT_FORM_DEPTH".into()));
    }
    let id = field.as_reference().ok();
    let object = match id {
        Some(id) => doc.get_object(id),
        None => Ok(field),
    }
    .map_err(|_| Error::Invalid("DOCUMENT_FORM".into()))?;
    let mut dict = object
        .as_dict()
        .map_err(|_| Error::Invalid("DOCUMENT_FORM".into()))?
        .clone();
    dict.remove(b"AA");
    let mut keep = id.is_some_and(|id| selected.contains(&id));
    if let Ok(kids) = dict.get(b"Kids") {
        let kids = kids
            .as_array()
            .map_err(|_| Error::Invalid("DOCUMENT_FORM".into()))?
            .clone();
        let mut retained = Vec::new();
        for kid in kids {
            if let Some(kid) = selected_form_field(doc, &kid, selected, depth + 1)? {
                retained.push(kid);
            }
        }
        keep |= !retained.is_empty();
        dict.set("Kids", retained);
    }
    if !keep {
        return Ok(None);
    }
    if let Some(id) = id {
        doc.objects.insert(id, dict.into());
        Ok(Some(field.clone()))
    } else {
        Ok(Some(dict.into()))
    }
}

fn disable_active_content(object: &mut lopdf::Object) {
    use lopdf::Object;
    let dict = match object {
        Object::Dictionary(dict) => dict,
        Object::Stream(stream) => &mut stream.dict,
        Object::Array(items) => {
            for item in items {
                disable_active_content(item);
            }
            return;
        }
        _ => return,
    };
    // Active payload objects are discarded too, not only their entry points.
    if dict
        .get(b"Type")
        .and_then(Object::as_name)
        .is_ok_and(|n| matches!(n, b"Action" | b"EmbeddedFile"))
        || dict.get(b"S").and_then(Object::as_name).is_ok_and(|n| {
            matches!(
                n,
                b"JavaScript"
                    | b"URI"
                    | b"Launch"
                    | b"GoTo"
                    | b"GoToR"
                    | b"GoToE"
                    | b"SubmitForm"
                    | b"ResetForm"
                    | b"ImportData"
                    | b"Rendition"
                    | b"Movie"
                    | b"Sound"
                    | b"Named"
                    | b"SetOCGState"
                    | b"Hide"
                    | b"Trans"
                    | b"GoTo3DView"
            )
        })
    {
        *object = Object::Null;
        return;
    }
    // Resource and appearance-state dictionaries use arbitrary names (including
    // A/AA/FS). Removing those names indiscriminately would erase visible glyphs,
    // fonts or selected appearance states. Only semantic PDF dictionaries have
    // action/file entry points; action payloads themselves were removed above.
    let semantic = dict
        .get(b"Type")
        .and_then(Object::as_name)
        .is_ok_and(|n| matches!(n, b"Catalog" | b"Page" | b"Pages" | b"Annot" | b"Filespec"))
        || dict
            .get(b"Subtype")
            .and_then(Object::as_name)
            .is_ok_and(|n| {
                matches!(
                    n,
                    b"Text"
                        | b"Link"
                        | b"FreeText"
                        | b"Line"
                        | b"Square"
                        | b"Circle"
                        | b"Polygon"
                        | b"PolyLine"
                        | b"Highlight"
                        | b"Underline"
                        | b"Squiggly"
                        | b"StrikeOut"
                        | b"Stamp"
                        | b"Caret"
                        | b"Ink"
                        | b"Popup"
                        | b"FileAttachment"
                        | b"Sound"
                        | b"Movie"
                        | b"Widget"
                        | b"Screen"
                        | b"PrinterMark"
                        | b"TrapNet"
                        | b"Watermark"
                        | b"3D"
                        | b"Redact"
                        | b"RichMedia"
                )
            })
        || dict
            .get(b"FT")
            .and_then(Object::as_name)
            .is_ok_and(|n| matches!(n, b"Tx" | b"Btn" | b"Ch" | b"Sig"))
        || dict.get(b"T").and_then(Object::as_str).is_ok()
        || dict.get(b"Fields").and_then(Object::as_array).is_ok();
    if semantic {
        for key in [
            b"A".as_slice(),
            b"AA",
            b"OpenAction",
            b"JS",
            b"JavaScript",
            b"URI",
            b"Launch",
            b"Next",
            b"EF",
            b"AF",
            b"FS",
            b"EmbeddedFiles",
            b"RichMediaContent",
            b"RichMediaSettings",
            b"Movie",
            b"Sound",
            b"XFA",
        ] {
            dict.remove(key);
        }
    }
    for (_, value) in dict.iter_mut() {
        disable_active_content(value);
    }
}

fn invalid_page_range() -> Error {
    Error::InvalidToolInput {
        path: "/pages".into(),
        hint: "Choose a page range within the document and selection limits.".into(),
    }
}

struct BoundedPdfOutput {
    bytes: Vec<u8>,
    limit: usize,
    exceeded: bool,
}

impl std::io::Write for BoundedPdfOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.len() > self.limit.saturating_sub(self.bytes.len()) {
            self.exceeded = true;
            return Err(std::io::Error::other("PDF output exceeds its byte limit"));
        }
        self.bytes.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

const MIN_PDF_DECODE_BYTES: usize = 16 * 1024 * 1024;
const MAX_PDF_OBJECTS: usize = 65_536;
const MAX_PDF_DEPTH: usize = 64;

mod pdf_scan;

fn flate_size(bytes: &[u8], remaining: u64) -> Result<u64> {
    use std::io::Read;

    std::io::copy(
        &mut flate2::read::ZlibDecoder::new(bytes).take(remaining.saturating_add(1)),
        &mut std::io::sink(),
    )
    .map_err(|_| Error::Invalid("DOCUMENT_STREAM".into()))
}

fn validate_pdf_objects(doc: &lopdf::Document, mut remaining: u64) -> Result<()> {
    use lopdf::Object;

    if doc.objects.len().max(doc.reference_table.entries.len()) > MAX_PDF_OBJECTS
        || doc.max_id as usize > MAX_PDF_OBJECTS
    {
        return Err(Error::RequestByteLimit);
    }
    let mut stack: Vec<_> = doc.objects.values().map(|object| (object, 0)).collect();
    stack.extend(doc.trailer.iter().map(|(_, item)| (item, 0)));
    while let Some((object, depth)) = stack.pop() {
        if depth > MAX_PDF_DEPTH {
            return Err(Error::RequestByteLimit);
        }
        let children = match object {
            Object::Array(items) => {
                stack.extend(items.iter().map(|item| (item, depth + 1)));
                continue;
            }
            Object::Dictionary(dict) => dict,
            Object::Stream(stream) => {
                // The raw structural streams have already consumed their budget.
                if stream.dict.has_type(b"ObjStm") || stream.dict.has_type(b"XRef") {
                    stack.extend(stream.dict.iter().map(|(_, item)| (item, depth + 1)));
                    continue;
                }
                let filters = stream.filters();
                let size = match filters.as_deref() {
                    Ok([b"FlateDecode"]) => flate_size(&stream.content, remaining)?,
                    Ok([b"DCTDecode"]) | Ok([b"JPXDecode"]) => {
                        let pixels = |key: &[u8]| {
                            stream
                                .dict
                                .get(key)
                                .and_then(Object::as_i64)
                                .ok()
                                .and_then(|value| u64::try_from(value).ok())
                                .filter(|value| *value > 0)
                                .ok_or_else(|| Error::Invalid("DOCUMENT_IMAGE_DIMENSIONS".into()))
                        };
                        pixels(b"Width")?
                            .saturating_mul(pixels(b"Height")?)
                            .saturating_mul(8)
                    }
                    Ok([]) => stream.content.len() as u64,
                    Err(_) if !stream.dict.has(b"Filter") => stream.content.len() as u64,
                    _ => return Err(Error::Unsupported("document_stream_filter".into())),
                };
                remaining = remaining.checked_sub(size).ok_or(Error::RequestByteLimit)?;
                &stream.dict
            }
            _ => continue,
        };
        stack.extend(children.iter().map(|(_, item)| (item, depth + 1)));
    }
    Ok(())
}

/// Parses and subsets with lopdf; None only inspects page count.
pub fn select_pdf(
    bytes: &[u8],
    range: Option<&PageRange>,
    max_pages: u32,
    max_bytes: usize,
) -> Result<(u32, Option<Vec<u8>>)> {
    if bytes.len() > max_bytes {
        return Err(Error::Invalid("DOCUMENT_BYTES_LIMIT".into()));
    }
    let decode_limit = bytes.len().saturating_mul(4).max(MIN_PDF_DECODE_BYTES);
    let remaining = pdf_scan::preflight(bytes, decode_limit as u64)?;
    let mut doc =
        lopdf::Document::load_mem(bytes).map_err(|_| Error::Invalid("DOCUMENT_PDF".into()))?;
    validate_pdf_objects(&doc, remaining)?;
    let pages = doc.get_pages();
    let count =
        u32::try_from(pages.len()).map_err(|_| Error::Invalid("DOCUMENT_PAGE_COUNT".into()))?;
    if count == 0 {
        return Err(Error::Invalid("DOCUMENT_PAGE_COUNT".into()));
    }
    let Some(range) = range else {
        return Ok((count, None));
    };
    range.validate().map_err(|_| invalid_page_range())?;
    if range.last > count || range.last - range.first + 1 > max_pages {
        return Err(invalid_page_range());
    }
    let remove: Vec<_> = pages
        .keys()
        .copied()
        .filter(|p| *p < range.first || *p > range.last)
        .collect();
    doc.delete_pages(&remove);
    let selected = doc
        .get_pages()
        .values()
        .filter_map(|id| doc.get_dictionary(*id).ok())
        .filter_map(|page| page.get(b"Annots").ok())
        .filter_map(|annots| match annots {
            lopdf::Object::Reference(id) => doc.get_object(*id).ok(),
            value => Some(value),
        })
        .filter_map(|annots| annots.as_array().ok())
        .flatten()
        .filter_map(|annot| annot.as_reference().ok())
        .collect();
    let form = doc
        .catalog()
        .ok()
        .and_then(|c| c.get(b"AcroForm").ok())
        .cloned();
    let form = if let Some(form) = form {
        let form = match &form {
            lopdf::Object::Reference(id) => doc.get_object(*id),
            object => Ok(object),
        }
        .map_err(|_| Error::Invalid("DOCUMENT_FORM".into()))?;
        let mut form = form
            .as_dict()
            .map_err(|_| Error::Invalid("DOCUMENT_FORM".into()))?
            .clone();
        if form.has(b"XFA") {
            return Err(Error::Unsupported("document_xfa".into()));
        }
        // Calculation order can retain fields from excluded pages. Only the
        // selected field tree and the defaults needed to display it survive.
        let discard = form
            .iter()
            .map(|(k, _)| k.clone())
            .filter(|k| {
                ![b"Fields".as_slice(), b"DR", b"DA", b"NeedAppearances", b"Q"]
                    .contains(&k.as_slice())
            })
            .collect::<Vec<_>>();
        for key in discard {
            form.remove(&key);
        }
        let fields = form
            .get(b"Fields")
            .and_then(lopdf::Object::as_array)
            .map_err(|_| Error::Invalid("DOCUMENT_FORM".into()))?
            .clone();
        let mut retained = Vec::new();
        for field in fields {
            if let Some(field) = selected_form_field(&mut doc, &field, &selected, 0)? {
                retained.push(field);
            }
        }
        form.set("Fields", retained);
        Some(form)
    } else {
        None
    };
    doc.trailer.remove(b"Info");
    if let Ok(catalog) = doc.catalog_mut() {
        let keys: Vec<_> = catalog
            .iter()
            .map(|(key, _)| key.clone())
            .filter(|k| k != b"Type" && k != b"Pages" && k != b"OCProperties")
            .collect();
        for key in keys {
            catalog.remove(&key);
        }
        if let Some(form) = form {
            catalog.set("AcroForm", form);
        }
    }
    for id in doc.get_pages().values() {
        if let Ok(page) = doc.get_dictionary_mut(*id) {
            page.remove(b"AA");
            page.remove(b"Metadata");
        }
    }
    for object in doc.objects.values_mut() {
        disable_active_content(object);
    }
    let mut trailer = lopdf::Object::Dictionary(std::mem::take(&mut doc.trailer));
    disable_active_content(&mut trailer);
    doc.trailer = trailer
        .as_dict()
        .map_err(|_| Error::Invalid("DOCUMENT_PDF".into()))?
        .clone();
    doc.prune_objects();
    let mut output = BoundedPdfOutput {
        bytes: Vec::new(),
        limit: max_bytes,
        exceeded: false,
    };
    if doc.save_to(&mut output).is_err() {
        return Err(if output.exceeded {
            Error::RequestByteLimit
        } else {
            Error::Invalid("DOCUMENT_PDF_OUTPUT".into())
        });
    }
    let output = output.bytes;
    Ok((count, Some(output)))
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DocumentViewInput {
    pub attachment: Attachment,
    pub pages: Option<PageRange>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceView {
    workspace: WorkspaceDocument,
    pages: Option<PageRange>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WorkspaceDocument {
    path: String,
    revision: u64,
    mime_type: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DocumentViewLimits {
    pub max_bytes: usize,
    pub max_selected_pages: u32,
    /// Per-operation timeout in milliseconds.
    pub timeout: u64,
}
impl Default for DocumentViewLimits {
    fn default() -> Self {
        Self {
            max_bytes: 16 * 1024 * 1024,
            max_selected_pages: 32,
            timeout: 60_000,
        }
    }
}
pub struct DocumentView<S, P, R, C> {
    pub resolver: ImageResolver<S, P>,
    pub external: Option<Arc<dyn AttachmentResolver>>,
    pub runs: Arc<R>,
    pub clock: C,
    pub output_access: Access,
    pub limits: DocumentViewLimits,
}
// Account for the source, lopdf's object graph and copied streams, and output.
fn pdf_weight(bytes: u64) -> Result<NonZeroUsize> {
    usize::try_from(bytes)
        .ok()
        .and_then(|bytes| bytes.checked_mul(8))
        .and_then(|bytes| bytes.checked_add(MIN_PDF_DECODE_BYTES))
        .and_then(NonZeroUsize::new)
        .ok_or(Error::RequestByteLimit)
}

pub(crate) async fn reserve_pdf(
    budget: &preparation::MemoryBudget,
    bytes: u64,
) -> Result<preparation::MemoryReservation> {
    budget
        .reserve_memory(pdf_weight(bytes)?)
        .await
        .map_err(|_| Error::RequestByteLimit)
}
#[derive(Serialize, Deserialize)]
struct PageRejection {
    path: String,
    hint: String,
}

impl<S: StandardToolStore, P: Policy, R: RunStore, C: Clock> DocumentView<S, P, R, C> {
    fn input(&self, input: Value) -> Result<DocumentViewInput> {
        let input: DocumentViewInput = serde_json::from_value(input)
            .map_err(|_| Error::Invalid("DOCUMENT_VIEW_INPUT".into()))?;
        let target = input.attachment.declaration();
        if target.bytes > self.limits.max_bytes as u64
            || self.limits.max_bytes == 0
            || self.limits.timeout == 0
            || self.limits.max_selected_pages == 0
        {
            return Err(Error::Invalid("DOCUMENT_BYTES_LIMIT".into()));
        }
        if !matches!(
            target.mime_type.as_str(),
            "application/pdf" | "image/png" | "image/jpeg" | "image/webp"
        ) {
            return Err(Error::Unsupported("document_view_mime".into()));
        }
        input.attachment.validate()?;
        if target.mime_type == "application/pdf"
            && pdf_weight(target.bytes)?.get()
                > self.resolver.store.preparation_budget().capacity_bytes()
        {
            return Err(Error::RequestByteLimit);
        }
        if matches!(
            input.attachment,
            Attachment::Stored(ImageReference::PdfSelection { .. })
        ) {
            return Err(Error::Unsupported("nested document selection".into()));
        }
        if matches!(input.attachment, Attachment::External(_)) && self.external.is_none() {
            return Err(Error::Unsupported("document_view_external_resolver".into()));
        }
        if let Some(pages) = &input.pages {
            pages.validate().map_err(|_| invalid_page_range())?;
            if pages.last - pages.first + 1 > self.limits.max_selected_pages {
                return Err(invalid_page_range());
            }
        }
        Ok(input)
    }
    async fn resolve_input(&self, run: &RunRecord, input: &Value) -> Result<DocumentViewInput> {
        if input.get("workspace").is_none() {
            return self.input(input.clone());
        }
        let selection: WorkspaceView = serde_json::from_value(input.clone())
            .map_err(|_| Error::Invalid("DOCUMENT_VIEW_INPUT".into()))?;
        let WorkspaceDocument {
            path,
            revision,
            mime_type,
        } = selection.workspace;
        logical_path(&path)?;
        if self.output_access.actor().owner != run.handle
            || self.output_access.actor() != self.output_access.namespace()
        {
            return Err(Error::PermissionDenied);
        }
        self.resolver
            .policy
            .authorize(run, &path, "document.view")?;
        let snapshot = self.resolver.store.snapshot(&self.output_access).await?;
        let file = snapshot
            .files
            .into_iter()
            .find(|file| file.path == path && file.revision == revision)
            .ok_or(Error::Conflict)?;
        if file
            .media_type
            .as_deref()
            .is_some_and(|stored| stored != mime_type)
        {
            return Err(Error::InvalidToolInput {
                path: "/workspace/mime_type".into(),
                hint: "Use the media type recorded for this file version.".into(),
            });
        }
        let attachment = Attachment::Stored(ImageReference::Workspace {
            namespace: snapshot.namespace,
            file,
            mime_type,
        });
        self.input(json!(DocumentViewInput {
            attachment,
            pages: selection.pages
        }))
    }

    async fn workspace_image(
        &self,
        run: &RunRecord,
        parsed: &DocumentViewInput,
    ) -> Result<Option<Value>> {
        let Attachment::Stored(reference @ ImageReference::Workspace { file, .. }) =
            &parsed.attachment
        else {
            return Ok(None);
        };
        if !reference.mime().starts_with("image/") {
            return Ok(None);
        }
        self.resolver
            .policy
            .authorize(run, &file.path, "document.view")?;
        if parsed
            .pages
            .as_ref()
            .is_some_and(|pages| pages.first != 1 || pages.last != 1)
        {
            return Err(invalid_page_range());
        }
        let bytes = self
            .resolver
            .read_reference(run, reference, "attachment.resolve", self.limits.max_bytes)
            .await?;
        self.resolver.limits.inspect(reference.mime(), &bytes)?;
        Ok(Some(
            json!({"page_count":1,"source":parsed,"image_inputs":[reference]}),
        ))
    }

    fn authorize(
        &self,
        run: &RunRecord,
        input: &DocumentViewInput,
        permission: &str,
    ) -> Result<()> {
        self.resolver.policy.authorize(
            run,
            &format!("attachment:{}", digest(&json!(input.attachment))),
            permission,
        )?;
        if let Attachment::Stored(reference) = &input.attachment {
            self.resolver.authorize(run, reference, permission)?;
        }
        Ok(())
    }
    async fn bound(&self, c: &ToolContext, input: &DocumentViewInput) -> Result<RunRecord> {
        if c.claim.run != self.output_access.actor().owner
            || self.output_access.actor() != self.output_access.namespace()
            || c.permission != "document.view"
            || c.account_binding != "documents"
        {
            return Err(Error::PermissionDenied);
        }
        let run = self.runs.get(&c.claim.run).await?;
        self.authorize(&run, input, "document.view")?;
        if let Attachment::Stored(reference) = &input.attachment {
            self.resolver
                .authorize_current(&run, reference, "document.view")
                .await?;
        }
        if let Attachment::External(target) = &input.attachment {
            self.external
                .as_ref()
                .ok_or(Error::PermissionDenied)?
                .authorize(c, "document.view", target)
                .map_err(|_| Error::PermissionDenied)?;
        }
        Ok(run)
    }
    fn binding(&self, c: &ToolContext, input: &Value) -> String {
        digest(&json!([
            c.claim.run,
            c.operation,
            c.attempt,
            input,
            self.limits,
            self.output_access.namespace()
        ]))
    }

    async fn prepared_result(
        &self,
        c: &ToolContext,
        input: &Value,
    ) -> Result<Option<ExternalResult>> {
        if c.claim.run != self.output_access.actor().owner
            || c.permission != "document.view"
            || c.account_binding != "documents"
        {
            return Err(Error::PermissionDenied);
        }
        let run = self.runs.get(&c.claim.run).await?;
        let receipt = match self
            .resolver
            .store
            .staged(
                &self.output_access,
                &format!("document-result-{}", self.binding(c, input)),
            )
            .await
        {
            Ok(receipt) => receipt,
            Err(Error::NotFound) => return Ok(None),
            Err(error) => return Err(error),
        };
        let StoredBody::Inline(bytes) = receipt.body else {
            return Err(Error::Storage);
        };
        let output: Value = serde_json::from_slice(&bytes).map_err(|_| Error::Storage)?;
        let source = self.input(output["source"].clone())?;
        self.authorize(&run, &source, "document.view")?;
        if input.get("workspace").is_some()
            && let Attachment::Stored(ImageReference::Workspace { file, .. }) = &source.attachment
        {
            self.resolver
                .policy
                .authorize(&run, &file.path, "document.view")?;
        }
        if let Attachment::External(target) = &source.attachment {
            self.external
                .as_ref()
                .ok_or(Error::PermissionDenied)?
                .authorize(c, "document.view", target)
                .map_err(|_| Error::PermissionDenied)?;
        }
        self.authorize_result(&run, &output).await?;
        if let Some(rejection) = output.get("invalid_input") {
            let PageRejection { path, hint } =
                serde_json::from_value(rejection.clone()).map_err(|_| Error::Storage)?;
            return Ok(Some(ExternalResult::Failed {
                code: "TOOL_INPUT_INVALID".into(),
                repair_hint: Some(format!("{path}: {hint}")),
                physical_evidence: None,
                usage: Usage::non_billable(NonBillableReason::RejectedBeforeExecution),
                retry_after: None,
                provider_diagnostic: None,
            }));
        }
        Ok(Some(applied(output)))
    }

    async fn evaluate(&self, c: &ToolContext, input: &Value) -> Result<Value> {
        let run = self.runs.get(&c.claim.run).await?;
        let parsed = self.resolve_input(&run, input).await?;
        let run = self.bound(c, &parsed).await?;
        if input.get("workspace").is_some()
            && let Some(output) = self.workspace_image(&run, &parsed).await?
        {
            return Ok(output);
        }
        let target = parsed.attachment.declaration();
        let reservation = if target.mime_type == "application/pdf" {
            Some(reserve_pdf(self.resolver.store.preparation_budget(), target.bytes).await?)
        } else {
            None
        };
        let bytes = match &parsed.attachment {
            Attachment::Stored(reference) => {
                self.resolver
                    .read_reference_reserved(
                        &run,
                        reference,
                        "attachment.resolve",
                        self.limits.max_bytes,
                        reservation.clone(),
                    )
                    .await?
            }
            Attachment::External(_) => {
                let result = self
                    .external
                    .as_ref()
                    .ok_or(Error::PermissionDenied)?
                    .resolve(c, "document.view", &target)
                    .await
                    .map_err(|_| Error::Invalid("ATTACHMENT_RESOLUTION".into()))?;
                result.validate(&target)?;
                match result.data() {
                    AttachmentData::Bytes(bytes) => bytes.clone(),
                    AttachmentData::Url(_) => {
                        return Err(Error::Unsupported("document_view_requires_bytes".into()));
                    }
                }
            }
        };
        let (_reservation, count, selected, selected_hash) = if let Some(reservation) = reservation
        {
            let pages = parsed.pages.clone();
            let max_pages = self.limits.max_selected_pages;
            let max_bytes = self.limits.max_bytes;
            let (reservation, selection) = reservation
                .run_blocking(move || {
                    let (count, selected) =
                        select_pdf(&bytes, pages.as_ref(), max_pages, max_bytes)?;
                    let hash = selected.as_deref().map(content_digest);
                    Ok::<_, Error>((count, selected, hash))
                })
                .await;
            let (count, selected, hash) = selection?;
            (Some(reservation), count, selected, hash)
        } else {
            self.resolver.limits.inspect(&target.mime_type, &bytes)?;
            if parsed
                .pages
                .as_ref()
                .is_some_and(|r| r.first != 1 || r.last != 1)
            {
                return Err(invalid_page_range());
            }
            (None, 1, Some(bytes), None)
        };
        let mut output = json!({"page_count":count,"source":parsed});
        if let Some(selected) = selected {
            let current = self.bound(c, &parsed).await?;
            self.resolver
                .policy
                .authorize(&current, "document.view", "attachment.save")?;
            let selection_source = if target.mime_type == "application/pdf" {
                match &parsed.attachment {
                    Attachment::Stored(ImageReference::Workspace {
                        namespace, file, ..
                    }) => Some(PdfSelectionSource::Workspace {
                        namespace: namespace.clone(),
                        file: file.clone(),
                    }),
                    Attachment::Stored(ImageReference::Artifact(artifact)) => {
                        Some(PdfSelectionSource::Artifact(artifact.clone()))
                    }
                    _ => None,
                }
            } else {
                None
            };
            let reference = match (&parsed.attachment, &parsed.pages, selection_source) {
                (_, Some(pages), Some(source)) => ImageReference::PdfSelection {
                    source,
                    pages: pages.clone(),
                    hash: selected_hash.ok_or(Error::Storage)?,
                    bytes: selected.len() as u64,
                },
                (Attachment::Stored(reference), _, _) if target.mime_type.starts_with("image/") => {
                    reference.clone()
                }
                _ => {
                    let hash = selected_hash.unwrap_or_else(|| content_digest(&selected));
                    let selection = digest(&json!([parsed, hash]));
                    let staged = self
                        .resolver
                        .store
                        .stage_named(
                            &self.output_access,
                            ArtifactSpec {
                                id: format!("document-view-{selection}"),
                                media_type: target.mime_type.clone(),
                                class: DataClass::Intermediate,
                            },
                            &selected,
                            self.clock.now(),
                        )
                        .await?;
                    ImageReference::Artifact(
                        self.resolver
                            .store
                            .save(&self.output_access, staged, self.clock.now())
                            .await?,
                    )
                }
            };
            if target.mime_type.starts_with("image/") {
                output["image_inputs"] = json!([reference]);
            } else {
                output["attachments"] = json!([Attachment::Stored(reference)]);
            }
        }
        Ok(output)
    }
}
fn applied(output: Value) -> ExternalResult {
    ExternalResult::Applied {
        physical_evidence: None,
        output,
        usage: Usage::measured(0, 0, 0),
        external_id: None,
    }
}
impl<S: StandardToolStore, P: Policy, R: RunStore, C: Clock> Tool for DocumentView<S, P, R, C> {
    fn progress(&self, _: &Value, output: &Value) -> Result<Vec<ToolProgress>> {
        let input = self.input(output["source"].clone())?;
        let (start, end) = match input.pages {
            Some(pages) => (u64::from(pages.first), u64::from(pages.last) + 1),
            None if input.attachment.declaration().mime_type == "application/pdf" => (0, 1),
            None => (1, 2),
        };
        // Use the fixed source identity and a separate path for page coordinates.
        Ok(vec![ToolProgress::Read {
            namespace: self.output_access.namespace().clone(),
            path: format!("document:{}", digest(&json!(input.attachment))),
            revision: 0,
            start,
            end,
        }])
    }

    fn descriptor(&self) -> ToolDescriptor {
        ToolDescriptor {
            name: "document.view".into(),
            version: format!(
                "document-view-5:{}",
                digest(&json!([
                    self.limits,
                    self.output_access.namespace(),
                    self.resolver.limits
                ]))
            ),
            account: "documents".into(),
            permission: "document.view".into(),
            capability:
                "Inspect PDF page count or attach selected PDF pages / PNG / JPEG / WebP to the next model input"
                    .into(),
            input_schema: json!({
                "type":"object",
                "properties":{
                    "attachment":{"type":"object"},
                    "workspace":{"type":"object","properties":{
                        "path":{"type":"string","description":"Logical path returned by files.list"},
                        "revision":{"type":"integer","minimum":0},
                        "mime_type":{"type":"string","enum":["application/pdf","image/png","image/jpeg","image/webp"]},
                    },"required":["path","revision","mime_type"],"additionalProperties":false},
                    "pages":{"type":["object","null"],"properties":{"first":{"type":"integer","minimum":1},"last":{"type":"integer","minimum":1}},"required":["first","last"],"additionalProperties":false},
                },
                "oneOf":[{"required":["attachment"]},{"required":["workspace"]}],
                "additionalProperties":false,
            }),
            output_schema: json!({"type":"object"}),
            side_effect: true,
            timeout: self.limits.timeout,
            max_output_bytes: 16384,
            reserve: Amount::default(),
            quantities: Default::default(),
            conflict_scope: None,
            retry: RetryPolicy {
                max_attempts: 1,
                backoff: 0,
                max_elapsed: self.limits.timeout,
            },
        }
    }
    fn requires_dispatch_preparation(&self) -> bool {
        true
    }

    async fn prepare_dispatch(&self, c: &ToolContext, input: &Value) -> Result<()> {
        if self.prepared_result(c, input).await?.is_some() {
            return Ok(());
        }
        let run = self.runs.get(&c.claim.run).await?;
        let now = self.clock.now();
        let timeout = c.deadline.map_or(self.limits.timeout, |deadline| {
            self.limits.timeout.min(deadline.saturating_sub(now))
        });
        if timeout == 0 {
            return Err(Error::Pending("document preparation deadline".into()));
        }
        let prepare = async {
            match self.evaluate(c, input).await {
                Err(Error::InvalidToolInput { path, hint }) => {
                    let source = self.resolve_input(&run, input).await?;
                    Ok(json!({"source":source,"invalid_input":PageRejection { path, hint }}))
                }
                outcome => outcome,
            }
        };
        let output = tokio::time::timeout(Duration::from_millis(timeout), prepare)
            .await
            .map_err(|_| Error::Pending("document preparation deadline".into()))??;
        let bytes = serde_json::to_vec(&output).map_err(|_| Error::Storage)?;
        if bytes.len() > self.descriptor().max_output_bytes {
            return Err(Error::RequestByteLimit);
        }
        self.resolver
            .store
            .stage_named(
                &self.output_access,
                ArtifactSpec {
                    id: format!("document-result-{}", self.binding(c, input)),
                    media_type: "application/json".into(),
                    class: DataClass::Checkpoint,
                },
                &bytes,
                self.clock.now(),
            )
            .await?;
        Ok(())
    }

    async fn quote(&self, run: &RunRecord, input: &Value) -> Result<Amount> {
        let input = self.resolve_input(run, input).await?;
        self.authorize(run, &input, "document.view")?;
        if let Attachment::Stored(reference) = &input.attachment {
            self.resolver
                .authorize_current(run, reference, "document.view")
                .await?;
        }
        Ok(Amount::default())
    }
    async fn authorize_result(&self, run: &RunRecord, output: &Value) -> Result<()> {
        let input = self.input(output["source"].clone())?;
        if output["image_inputs"]
            .get(0)
            .is_some_and(|v| v.get("Workspace").is_some())
            && let Attachment::Stored(ImageReference::Workspace { file, .. }) = &input.attachment
        {
            self.resolver
                .policy
                .authorize(run, &file.path, "document.view")?;
        }
        self.authorize(run, &input, "attachment.retrieve")?;
        if let Attachment::Stored(reference) = &input.attachment {
            self.resolver
                .authorize_current(run, reference, "attachment.retrieve")
                .await?;
        }
        for key in ["attachments", "image_inputs"] {
            if let Some(refs) = output.get(key).and_then(Value::as_array) {
                for reference in refs {
                    let reference: ImageReference = if key == "attachments" {
                        match serde_json::from_value::<Attachment>(reference.clone())
                            .map_err(|_| Error::Storage)?
                        {
                            Attachment::Stored(r) => r,
                            _ => return Err(Error::Storage),
                        }
                    } else {
                        serde_json::from_value(reference.clone()).map_err(|_| Error::Storage)?
                    };
                    self.resolver
                        .authorize_current(run, &reference, "attachment.retrieve")
                        .await?;
                }
            }
        }
        Ok(())
    }
    async fn lookup(&self, c: &ToolContext, input: Value) -> Result<Lookup> {
        match self.prepared_result(c, &input).await {
            Ok(Some(result)) => Ok(Lookup::Found(result)),
            Ok(None) => Ok(Lookup::Pending),
            Err(Error::PermissionDenied)
                if c.claim.run == self.output_access.actor().owner
                    && c.permission == "document.view"
                    && c.account_binding == "documents" =>
            {
                Ok(Lookup::Found(ExternalResult::Failed {
                    code: "PERMISSION_DENIED".into(),
                    repair_hint: None,
                    physical_evidence: None,
                    usage: Usage::non_billable(NonBillableReason::RejectedBeforeExecution),
                    retry_after: None,
                    provider_diagnostic: None,
                }))
            }
            Err(error) => Err(error),
        }
    }

    async fn invoke(&self, c: &ToolContext, input: Value) -> Result<ExternalResult> {
        self.prepared_result(c, &input).await?.ok_or(Error::Storage)
    }
}

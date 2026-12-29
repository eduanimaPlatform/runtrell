# Document views and visible PDF content

The [attachment contract](attachments.md) defines authorization, fixed versions,
session replay and saved-result recovery. `DocumentView` uses the
existing `lopdf` parser and storage references; it does not render or transcribe
documents. Image inputs reuse the [existing image inspector](images.md).

Page selection retains `Annots`, normal/state appearance streams (`AP`), markup,
Ink and Stamp content, and widget values. It retains the selected widgets' field
ancestors and AcroForm `DR`, `DA`, `NeedAppearances` for rendering inherited
values. Other pages' fields are pruned. Existing appearances are preserved
instead of flattened: this avoids introducing a renderer, synthesizing fonts or
changing annotation placement. No new appearance is synthesized; XFA is rejected
because silently dropping dynamic form content would lose visible information.
Optional-content configuration is retained for layer visibility.

The transformer follows references from selected pages and their display
resources. It disables actions (`A`, `AA`, `OpenAction`), JavaScript, URI/Launch
payloads, embedded-file references and multimedia activation before following
references from each copied object. Action entry points are removed from semantic PDF dictionaries;
arbitrary resource/appearance names such as `A` and `AA` remain valid names.
Visible annotation data and active behavior are separate concerns. This is a
bounded view transformation, not a general-purpose PDF security certification.

PDF without a range only reports page count. PNG/JPEG/WebP without a range attach
the single inspected image; an explicit image range must be `1..1`. MIME opt-in,
dimensions and byte limits come from the existing `ImageLimits`. OpenAI, Gemini
and OpenRouter support this ordinary image route when host-enabled; OpenRouter
rejects the separate document route. No additional image decoder is used.

For Workspace content, pass a logical path, the revision reported by the file
catalog and the media type. For example, a raster request can be
`{"workspace":{"path":"input/chart.png","revision":1,"mime_type":"image/png"}}`.
The tool authorizes the path and pins the file from the authorized Workspace
snapshot. A logical raster returns the ordinary `image_inputs` result using
that fixed reference. History retains the result under the standard attachment
contract. The source file supplies the image bytes directly. Logical PDF views
and stored PDF artifacts produce a `PdfSelection`. The result records the fixed
source, inclusive page range, expected length and SHA-256. During model
preparation, the runtime reauthorizes the source, reads it, rebuilds the
selection and checks its length and hash. Keep the pinned workspace revision or
artifact available until its last use. External `AttachmentResolver` inputs
can be linked as workspace references for the same behavior. Unlinked
resolver inputs publish their selected PDF as a staged artifact.
An `AttachmentResolver` reports temporary source failures as
`ResolutionError::Unavailable`. Document preparation releases its unsent
attempt for retry when the source is unavailable.

Pass the worker resources to the data store with
`DataStore::with_preparation_budget(resources.clone())`. Document views admit
source bytes, transformation workspace and staged output before reading. The
PDF workspace estimate is eight times the declared PDF bytes plus 16 MiB.
Reconstructing a saved PDF selection reuses the supplied reservation or
obtains one if the read is standalone. Plain and workspace images also use
the worker budget. A weight that cannot fit is rejected before reading, and
the reservation stays with any blocking transformation or save after
cancellation. The default budget permits one synchronous stage with 256 MiB
of byte capacity. The transformer bounds input and output length,
object count, direct-object nesting and the decoded size of supported
streams. Its expansion budget is the larger of 16 MiB and four times the
input length. Before loading the PDF with lopdf, the transformer checks
cross-reference and object streams with the same budget used by the
document-graph checks. Structural streams require a direct length and either
plain content or a single Flate filter without decode parameters. In PDFs
with cross-reference streams, other streams also need direct lengths so
resolving a length cannot trigger an unchecked container decode. Encryption
is checked in the cross-reference trailers and streams reachable from the
final cross-reference offset.

The Runtime prepares the local result after applying its approval policy and
before recording the send. It stores the metadata result as a single durable
checkpoint receipt bound to the operation ID, attempt and input. A preparation
timeout leaves an unsent intent, so retry can reuse the receipt or prepare
again. Unsupported or over-limit inputs receive a correctable tool failure.
Refusals during dispatch preparation settle the unsent attempt at zero. Invocation and reconciliation read the receipt and check live
authorization before exposing its result. Keep checkpoint receipts available
until the operation has settled.

If model attachment admission rejects a tool result, the runtime retains the
references as text and records the repair attempt with the tool answer.
The tool correction limit and the configured no-progress threshold bound
further selection attempts. Repeated rejection of the same selection can end
the run with a typed progress stop.

Hosts that call the tool directly supply the same operation context and input
to `Tool::prepare_dispatch` before `Tool::invoke`. Host approval applies before
the preparation call.


## Extracting individual pages

Use `PdfPages::parse` to preflight and parse the original once. The
`pages` iterator yields one bounded, sanitized PDF per selected page in source
order. Pass an inclusive, one-based `PageRange` for a subset, or `None` for
all pages. The caller supplies a maximum number of pages for each iteration
and can consume each result before requesting the next one.

```rust
use runtrell::document_view::PdfPages;

let pdf = PdfPages::parse(original_bytes, max_pdf_bytes)?;
for page in pdf.pages(None, max_pages)? {
    process_page(&page?)?;
}
```

Use `PdfPages::page_count` to inspect the physical page count and
`select_pdf` to produce a single PDF containing a contiguous range.

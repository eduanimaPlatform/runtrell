// SPDX-License-Identifier: Apache-2.0
use base64::{Engine, engine::general_purpose::STANDARD};
use runtrell::{
    attachments::*, data::*, document_view::*, images::*, memory::MemoryStore, preparation::*, *,
};
use serde_json::{Value, json};
use std::{
    future::pending,
    num::NonZeroUsize,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Notify;

struct TestClock;
impl Clock for TestClock {
    fn now(&self) -> u64 {
        0
    }

    async fn wait_until(&self, _: u64) {
        pending::<()>().await;
    }
}

struct Allow;
impl Policy for Allow {
    fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
        Ok(())
    }
}

async fn view(
    budget: MemoryBudget,
    external: Option<Arc<dyn AttachmentResolver>>,
) -> (
    DocumentView<DataStore, Allow, MemoryStore, TestClock>,
    ToolContext,
) {
    let runs = Arc::new(MemoryStore::default());
    let account = runs
        .create_account("tenant", Amount::new(100, 100), None)
        .await
        .unwrap();
    let handle = runs
        .start(RunSpec::new("tenant", "view", account, "Inspect image"))
        .await
        .unwrap();
    let claim = runs.claim(&handle, "worker", 0, 60000).await.unwrap();
    let access = Access::owner(Namespace {
        owner: handle,
        agent: "main".into(),
    });
    let tool = DocumentView {
        resolver: ImageResolver {
            store: DataStore::memory(StoragePolicy::default()).with_preparation_budget(budget),
            policy: Allow,
            accesses: vec![access.clone()],
            limits: ImageLimits::default(),
        },
        external,
        runs,
        clock: TestClock,
        output_access: access,
        limits: DocumentViewLimits::default(),
    };
    let context = ToolContext {
        claim,
        managed_send: None,
        recovery_proof: None,
        principal: "tenant".into(),
        operation: "view".into(),
        attempt: 1,
        deadline: None,
        permission: "document.view".into(),
        additional_permissions: vec![],
        account_binding: "documents".into(),
    };
    (tool, context)
}

struct ExternalImage {
    bytes: Vec<u8>,
    reads: AtomicUsize,
    failure: Mutex<Option<ResolutionError>>,
    entered: Notify,
    release: Notify,
}
impl AttachmentResolver for ExternalImage {
    fn authorize(
        &self,
        _: &ToolContext,
        _: &str,
        _: &ExternalAttachment,
    ) -> std::result::Result<(), ResolutionError> {
        Ok(())
    }

    fn resolve<'a>(
        &'a self,
        _: &'a ToolContext,
        _: &'a str,
        target: &'a ExternalAttachment,
        _reservation: MemoryReservation,
    ) -> ResolveFuture<'a> {
        Box::pin(async move {
            self.reads.fetch_add(1, Ordering::SeqCst);
            if let Some(error) = self.failure.lock().unwrap().take() {
                return Err(error);
            }
            self.entered.notify_one();
            self.release.notified().await;
            Ok(ResolvedAttachment::bytes(
                target.clone(),
                self.bytes.clone(),
            ))
        })
    }
}

fn one_pixel_png() -> Vec<u8> {
    STANDARD
        .decode(concat!(
            "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAAAAAA6fptV",
            "AAAACklEQVR4nGNgAAAAAgABSK+kcQAAAABJRU5ErkJggg==",
        ))
        .unwrap()
}

fn external_image() -> (Arc<ExternalImage>, Value) {
    let bytes = one_pixel_png();
    let input = json!({"attachment": Attachment::External(ExternalAttachment {
        reference_id: "image".into(),
        version: "1".into(),
        pages: None,
        mime_type: "image/png".into(),
        bytes: bytes.len() as u64,
        digest: content_digest(&bytes),
    })});
    let source = Arc::new(ExternalImage {
        bytes,
        reads: AtomicUsize::new(0),
        failure: Mutex::new(None),
        entered: Notify::new(),
        release: Notify::new(),
    });
    (source, input)
}

#[tokio::test]
async fn transient_external_document_resolution_can_be_retried() {
    let budget = MemoryBudget::new(NonZeroUsize::MIN, NonZeroUsize::new(4096).unwrap()).unwrap();
    let (source, input) = external_image();
    let (tool, context) = view(budget, Some(source.clone())).await;
    *source.failure.lock().unwrap() = Some(ResolutionError::Unavailable);
    let failure = tool.prepare_dispatch(&context, &input).await;
    assert_eq!(failure, Err(Error::TransientStorage));
    assert!(failure.unwrap_err().interrupts_dispatch());
    source.release.notify_one();
    tool.prepare_dispatch(&context, &input).await.unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn unsupported_and_oversized_documents_are_correctable_before_resolution() {
    let budget = MemoryBudget::new(NonZeroUsize::MIN, NonZeroUsize::new(4096).unwrap()).unwrap();
    let (source, input) = external_image();
    let (mut tool, context) = view(budget, Some(source.clone())).await;
    let run = tool.runs.get(&context.claim.run).await.unwrap();

    let mut unsupported = input.clone();
    unsupported["attachment"]["External"]["mime_type"] = json!("text/plain");
    assert!(matches!(
        tool.quote(&run, &unsupported).await,
        Err(Error::InvalidToolInput { .. })
    ));

    tool.limits.max_bytes = source.bytes.len() - 1;
    assert!(matches!(
        tool.quote(&run, &input).await,
        Err(Error::InvalidToolInput { .. })
    ));
    tool.limits.max_bytes = DocumentViewLimits::default().max_bytes;
    tool.resolver.limits.max_image_bytes = source.bytes.len() - 1;
    assert!(matches!(
        tool.quote(&run, &input).await,
        Err(Error::InvalidToolInput { .. })
    ));
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn document_view_reclaims_memory_before_opening_external_image() {
    let (source, input) = external_image();
    let capacity = NonZeroUsize::new(3 * source.bytes.len()).unwrap();
    let budget = MemoryBudget::new(NonZeroUsize::MIN, capacity).unwrap();
    let (tool, context) = view(budget.clone(), Some(source.clone())).await;
    let held = Mutex::new(Some(budget.reserve_memory(capacity).await.unwrap()));
    budget.register_reclaimer(move || held.lock().unwrap().take().is_some());

    source.release.notify_one();
    tokio::time::timeout(
        Duration::from_secs(60),
        tool.prepare_dispatch(&context, &input),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn external_image_admits_before_resolution_and_releases_on_cancel_or_save() {
    let (source, input) = external_image();
    let capacity = NonZeroUsize::new(3 * source.bytes.len()).unwrap();
    let budget = MemoryBudget::new(NonZeroUsize::MIN, capacity).unwrap();
    let (tool, context) = view(budget.clone(), Some(source.clone())).await;
    let held = budget.reserve_memory(capacity).await.unwrap();
    let mut prepare = Box::pin(tool.prepare_dispatch(&context, &input));
    tokio::time::timeout(Duration::from_secs(60), async {
        while !budget.has_waiters() {
            tokio::select! {
                result = &mut prepare => panic!("preparation completed while budget exhausted: {result:?}"),
                _ = source.entered.notified() => panic!("resolver opened bytes while budget exhausted"),
                () = tokio::task::yield_now() => {}
            }
        }
    })
    .await
    .expect("preparation must wait for memory admission");
    assert_eq!(source.reads.load(Ordering::SeqCst), 0);
    drop(prepare);

    drop(held);
    let mut prepare = Box::pin(tool.prepare_dispatch(&context, &input));
    tokio::select! {
        result = &mut prepare => panic!("preparation completed before resolver released: {result:?}"),
        _ = source.entered.notified() => {}
        _ = tokio::time::sleep(Duration::from_secs(60)) => panic!("resolver did not start"),
    }
    assert_eq!(source.reads.load(Ordering::SeqCst), 1);
    let mut capacity_waiter = Box::pin(budget.reserve_memory(capacity));
    assert!(futures_util::poll!(&mut capacity_waiter).is_pending());
    drop(prepare);
    drop(
        tokio::time::timeout(Duration::from_secs(60), capacity_waiter)
            .await
            .unwrap()
            .unwrap(),
    );

    source.release.notify_one();
    tokio::time::timeout(
        Duration::from_secs(60),
        tool.prepare_dispatch(&context, &input),
    )
    .await
    .unwrap()
    .unwrap();
    assert_eq!(source.reads.load(Ordering::SeqCst), 2);
    let ExternalResult::Applied { output, .. } = tool.invoke(&context, input).await.unwrap() else {
        panic!("expected applied document view");
    };
    assert_eq!(output["page_count"], 1);
    assert!(output["image_inputs"][0]["Artifact"].is_object());
    drop(
        tokio::time::timeout(Duration::from_secs(60), budget.reserve_memory(capacity))
            .await
            .unwrap()
            .unwrap(),
    );
}

struct WorkspaceBody {
    bytes: Vec<u8>,
    reads: AtomicUsize,
}
impl BodySource for WorkspaceBody {
    fn read_peak_bytes(&self, _: u64, range_bytes: usize) -> Result<usize> {
        Ok(2 * range_bytes)
    }

    fn read_range(
        &self,
        _: &Access,
        _: &ExternalBody,
        range: std::ops::Range<u64>,
        reservation: &MemoryReservation,
    ) -> Result<Vec<u8>> {
        assert!(reservation.weight_bytes() >= 2 * (range.end - range.start) as usize);
        self.reads.fetch_add(1, Ordering::SeqCst);
        Ok(self.bytes[range.start as usize..range.end as usize].to_vec())
    }
}

fn one_page_pdf() -> Vec<u8> {
    use lopdf::{Document, dictionary};
    let mut document = Document::with_version("1.7");
    let tree = document.new_object_id();
    let page = document.add_object(dictionary! {
        "Type" => "Page",
        "Parent" => tree,
        "MediaBox" => vec![0.into(), 0.into(), 100.into(), 100.into()],
    });
    document.objects.insert(
        tree,
        dictionary! {"Type" => "Pages", "Kids" => vec![lopdf::Object::Reference(page)], "Count" => 1}
            .into(),
    );
    let catalog = document.add_object(dictionary! {"Type" => "Catalog", "Pages" => tree});
    document.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    document.save_to(&mut bytes).unwrap();
    bytes
}

#[tokio::test]
async fn stored_images_and_pdf_admit_once_before_reading_the_workspace_body() {
    for (mime, bytes, workspace_input) in [
        ("image/png", one_pixel_png(), true),
        ("image/png", one_pixel_png(), false),
        ("application/pdf", one_page_pdf(), true),
    ] {
        let is_pdf = mime == "application/pdf";
        // The source advertises both a range and a scratch copy. A PDF keeps
        // its larger workspace reservation across that same read.
        let capacity = NonZeroUsize::new(if is_pdf {
            16 * 1024 * 1024 + 8 * bytes.len()
        } else {
            2 * bytes.len()
        })
        .unwrap();
        let budget = MemoryBudget::new(NonZeroUsize::MIN, capacity).unwrap();
        let (mut tool, context) = view(budget.clone(), None).await;
        let body = ExternalBody {
            version_id: "view".into(),
            media_type: mime.into(),
            bytes: bytes.len() as u64,
            hash: content_digest(&bytes),
        };
        let source = Arc::new(WorkspaceBody {
            bytes,
            reads: AtomicUsize::new(0),
        });
        tool.resolver.store = tool.resolver.store.with_body_source(source.clone());
        let file = tool
            .resolver
            .store
            .link_external(&tool.output_access, "source", None, body)
            .await
            .unwrap();
        let mut input = if workspace_input {
            json!({"workspace":{"path":file.path,"revision":file.revision,"mime_type":mime}})
        } else {
            json!({"attachment":Attachment::Stored(ImageReference::Workspace {
                namespace: tool.output_access.namespace().clone(),
                file,
                mime_type: mime.into(),
            })})
        };
        if is_pdf {
            input["pages"] = json!({"first":1,"last":1});
        }

        let held = budget.reserve_memory(capacity).await.unwrap();
        let mut prepare = Box::pin(tool.prepare_dispatch(&context, &input));
        tokio::time::timeout(Duration::from_secs(60), async {
            while !budget.has_waiters() {
                tokio::select! {
                    result = &mut prepare => panic!("preparation completed while budget exhausted: {result:?}"),
                    () = tokio::task::yield_now() => {}
                }
            }
        })
        .await
        .expect("preparation must wait before reading the stored source");
        assert_eq!(source.reads.load(Ordering::SeqCst), 0);
        drop(held);
        tokio::time::timeout(Duration::from_secs(60), prepare)
            .await
            .unwrap()
            .unwrap();
        assert!(source.reads.load(Ordering::SeqCst) > 0);

        let ExternalResult::Applied { output, .. } = tool.invoke(&context, input).await.unwrap()
        else {
            panic!("expected applied document view");
        };
        assert_eq!(output["page_count"], 1);
        if is_pdf {
            assert!(output["attachments"][0]["Stored"]["PdfSelection"].is_object());
        } else {
            assert!(output["image_inputs"][0]["Workspace"].is_object());
        }
    }
}

struct HoldingArtifactStore {
    entered: Notify,
    release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    bodies: MemoryBodySource,
}
impl BodySource for HoldingArtifactStore {
    fn read_range(
        &self,
        access: &Access,
        body: &ExternalBody,
        range: std::ops::Range<u64>,
        reservation: &MemoryReservation,
    ) -> Result<Vec<u8>> {
        self.bodies.read_range(access, body, range, reservation)
    }

    fn put(&self, access: &Access, body: &ExternalBody, bytes: &[u8]) -> Result<()> {
        self.entered.notify_one();
        self.release
            .lock()
            .unwrap()
            .recv_timeout(Duration::from_secs(60))
            .map_err(|_| Error::Storage)?;
        self.bodies.put(access, body, bytes)
    }
}

#[tokio::test]
async fn cancelled_document_view_keeps_its_reservation_until_artifact_io_ends() {
    let (source, input) = external_image();
    let capacity = NonZeroUsize::new(3 * source.bytes.len()).unwrap();
    let budget = MemoryBudget::new(NonZeroUsize::MIN, capacity).unwrap();
    source.release.notify_one();
    let (release, receiver) = std::sync::mpsc::channel();
    let storage = Arc::new(HoldingArtifactStore {
        entered: Notify::new(),
        release: std::sync::Mutex::new(receiver),
        bodies: MemoryBodySource::default(),
    });
    let (mut tool, context) = view(budget.clone(), Some(source)).await;
    tool.resolver.store = tool
        .resolver
        .store
        .with_body_source(storage.clone())
        .with_inline_body_limit(1);

    let mut prepare = Box::pin(tool.prepare_dispatch(&context, &input));
    tokio::select! {
        result = &mut prepare => panic!("preparation completed before artifact write released: {result:?}"),
        _ = storage.entered.notified() => {}
        _ = tokio::time::sleep(Duration::from_secs(60)) => panic!("artifact write did not start"),
    }
    drop(prepare);
    let mut capacity_waiter = Box::pin(budget.reserve_memory(capacity));
    assert!(futures_util::poll!(&mut capacity_waiter).is_pending());
    release.send(()).unwrap();
    drop(
        tokio::time::timeout(Duration::from_secs(60), capacity_waiter)
            .await
            .unwrap()
            .unwrap(),
    );
}

// SPDX-License-Identifier: Apache-2.0
use runtrell::{Error, attachments::*, data::content_digest, document_view::select_pdf};

#[test]
fn bytes_validate_content_version_and_range() {
    let target = ExternalAttachment {
        reference_id: "file".into(),
        version: "v1".into(),
        pages: Some(PageRange { first: 2, last: 3 }),
        mime_type: "application/pdf".into(),
        bytes: 3,
        digest: content_digest(b"abc"),
    };
    ResolvedAttachment::bytes(target.clone(), b"abc".to_vec())
        .validate(&target)
        .unwrap();
    assert!(
        ResolvedAttachment::bytes(target.clone(), b"abd".to_vec())
            .validate(&target)
            .is_err()
    );
    let mut changed = target.clone();
    changed.version = "v2".into();
    assert!(
        ResolvedAttachment::url(changed, "https://example.test/one")
            .validate(&target)
            .is_err()
    );
    for url in ["https://example.test/one", "https://example.test/two"] {
        ResolvedAttachment::url(target.clone(), url)
            .validate(&target)
            .unwrap();
    }
}
#[test]
fn pdf_rejects_malformed_data_and_invalid_ranges() {
    assert!(select_pdf(b"not pdf", Some(&PageRange { first: 1, last: 1 }), 10, 1024).is_err());
    assert!(PageRange { first: 0, last: 1 }.validate().is_err());
    assert!(PageRange { first: 2, last: 1 }.validate().is_err());
}

fn pdf_with_nested_catalog_array(depth: usize) -> Vec<u8> {
    let array = format!("{}{}", "[".repeat(depth), "]".repeat(depth));
    pdf_with_catalog_value(&array, "")
}

#[test]
fn regression_accepts_pdf_with_encrypt_text_in_body() {
    let pdf = pdf_with_catalog_value("(The example dictionary is << /Encrypt 1 0 R >>)", "");
    assert!(select_pdf(&pdf, None, 1, pdf.len()).is_ok());
}

#[test]
fn pdf_rejects_encrypt_in_active_cross_references() {
    let expected = Err(Error::Unsupported("encrypted_pdf".into()));
    let table = pdf_with_catalog_value("[]", "/Encrypt 1 0 R");
    assert_eq!(select_pdf(&table, None, 1, table.len()), expected);

    let mut doc = lopdf::Document::load_mem(&pdf_with_nested_catalog_array(1)).unwrap();
    doc.reference_table.cross_reference_type = lopdf::xref::XrefType::CrossReferenceStream;
    doc.trailer.set("Encrypt", lopdf::Object::Reference((1, 0)));
    let mut stream = Vec::new();
    doc.save_to(&mut stream).unwrap();
    assert_eq!(select_pdf(&stream, None, 1, stream.len()), expected);
}

fn pdf_with_catalog_value(value: &str, trailer_fields: &str) -> Vec<u8> {
    let mut pdf = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R /X ");
    pdf.extend_from_slice(value.as_bytes());
    pdf.extend_from_slice(b" >>\nendobj\n");
    offsets.push(pdf.len());
    pdf.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
    offsets.push(pdf.len());
    pdf.extend_from_slice(
        b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >>\nendobj\n",
    );
    let xref = pdf.len();
    pdf.extend_from_slice(b"xref\n0 4\n0000000000 65535 f \n");
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!("trailer\n<< /Size 4 /Root 1 0 R {trailer_fields} >>\nstartxref\n{xref}\n%%EOF\n")
            .as_bytes(),
    );
    pdf
}

#[test]
fn pdf_rejects_deeply_nested_objects_without_aborting() {
    if std::env::var_os("RUNTRELL_NESTED_PDF_TEST_CHILD").is_some() {
        let pdf = pdf_with_nested_catalog_array(10_380);
        assert!(select_pdf(&pdf, None, 1, pdf.len()).is_err());
        return;
    }

    let control = pdf_with_nested_catalog_array(1);
    assert_eq!(select_pdf(&control, None, 1, control.len()).unwrap().0, 1);

    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "pdf_rejects_deeply_nested_objects_without_aborting",
        ])
        .env("RUNTRELL_NESTED_PDF_TEST_CHILD", "1")
        .spawn()
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("nested PDF parser child exceeded 30 seconds");
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                panic!("nested PDF parser child status failed: {error}");
            }
        }
    };
    assert!(
        status.success(),
        "nested PDF parser child exited with {status:?}"
    );
}

#[test]
fn selected_pdf_preserves_visible_annotations_and_form_appearance_without_actions() {
    use lopdf::{Document, Object, Stream, dictionary};
    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let resources = dictionary! {"Font"=>dictionary! {"F1"=>font,"A"=>font,"AA"=>font}};
    let mut annots: Vec<Object> = Vec::new();
    for (kind, visible) in [
        ("FreeText", "NOTE"),
        ("Highlight", "MARK"),
        ("Ink", "HAND"),
        ("Stamp", "STAMP"),
        ("Widget", "VALUE"),
    ] {
        let ap = doc.add_object(Stream::new(dictionary! {"Type"=>"XObject","Subtype"=>"Form","BBox"=>vec![0.into(),0.into(),100.into(),20.into()],"Resources"=>resources.clone()}, format!("BT /F1 10 Tf ({visible}) Tj ET").into_bytes()));
        let mut annot = dictionary! {"Type"=>"Annot","Subtype"=>kind,"Rect"=>vec![0.into(),0.into(),100.into(),20.into()],"AP"=>dictionary! {"N"=>ap},"AA"=>dictionary! {"E"=>dictionary! {"S"=>"JavaScript","JS"=>Object::string_literal("evil()")}}};
        if kind == "Widget" {
            annot.set("FT", Object::Name(b"Tx".to_vec()));
            annot.set("T", Object::string_literal("field"));
            annot.set("V", Object::string_literal("VALUE"));
        }
        annots.push(doc.add_object(annot).into());
    }
    let widget = annots.last().unwrap().clone();
    let removed = doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Widget","FT"=>"Tx","T"=>Object::string_literal("REMOVED_FIELD"),"V"=>Object::string_literal("REMOVED_VALUE")});
    let field = doc.add_object(dictionary! {"FT"=>"Tx","T"=>Object::string_literal("parent"),"V"=>Object::string_literal("VALUE"),"Kids"=>vec![widget.clone(),removed.into()]});
    doc.get_dictionary_mut(widget.as_reference().unwrap())
        .unwrap()
        .set("Parent", field);
    doc.get_dictionary_mut(removed)
        .unwrap()
        .set("Parent", field);
    annots.push(doc.add_object(dictionary! {"Type"=>"Annot","Subtype"=>"Link","Rect"=>vec![0.into(),0.into(),100.into(),20.into()],"A"=>dictionary! {"S"=>"URI","URI"=>Object::string_literal("https://evil.test")}}).into());
    let content = doc.add_object(Stream::new(dictionary! {}, b"q Q".to_vec()));
    let page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>tree,"MediaBox"=>vec![0.into(),0.into(),200.into(),200.into()],"Contents"=>content,"Annots"=>annots,"AA"=>dictionary! {"O"=>dictionary! {"S"=>"JavaScript","JS"=>Object::string_literal("evil()")}}});
    let other_page = doc.add_object(dictionary! {"Type"=>"Page","Parent"=>tree,"MediaBox"=>vec![0.into(),0.into(),200.into(),200.into()],"Annots"=>vec![removed.into()]});
    doc.objects.insert(
        tree,
        dictionary! {"Type"=>"Pages","Kids"=>vec![page.into(),other_page.into()],"Count"=>2}.into(),
    );
    let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>tree,"AcroForm"=>dictionary! {"Fields"=>vec![field.into()],"CO"=>vec![removed.into()],"DR"=>resources,"DA"=>Object::string_literal("/F1 10 Tf 0 g"),"NeedAppearances"=>true},"OpenAction"=>dictionary! {"S"=>"JavaScript","JS"=>Object::string_literal("evil()")}});
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    let (_, selected) =
        select_pdf(&bytes, Some(&PageRange { first: 1, last: 1 }), 4, 100_000).unwrap();
    let selected = Document::load_mem(&selected.unwrap()).unwrap();
    assert!(!selected.objects.contains_key(&removed));
    assert!(!selected.objects.contains_key(&other_page));
    assert_eq!(
        selected
            .get_dictionary(field)
            .unwrap()
            .get(b"Kids")
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        1
    );
    let page = selected
        .get_dictionary(*selected.get_pages().values().next().unwrap())
        .unwrap();
    let annotations = page.get(b"Annots").unwrap().as_array().unwrap();
    assert_eq!(annotations.len(), 6);
    for annotation in &annotations[..5] {
        let annotation = selected
            .get_dictionary(annotation.as_reference().unwrap())
            .unwrap();
        assert!(!annotation.has(b"A") && !annotation.has(b"AA"));
        let ap = annotation
            .get(b"AP")
            .unwrap()
            .as_dict()
            .unwrap()
            .get(b"N")
            .unwrap()
            .as_reference()
            .unwrap();
        assert!(
            !selected
                .get_object(ap)
                .unwrap()
                .as_stream()
                .unwrap()
                .content
                .is_empty()
        );
    }
    let form = selected
        .catalog()
        .unwrap()
        .get(b"AcroForm")
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(form.has(b"DR") && form.has(b"DA") && form.has(b"NeedAppearances"));
    assert_eq!(form.get(b"Fields").unwrap().as_array().unwrap().len(), 1);
    let fonts = form
        .get(b"DR")
        .unwrap()
        .as_dict()
        .unwrap()
        .get(b"Font")
        .unwrap()
        .as_dict()
        .unwrap();
    assert!(fonts.has(b"A") && fonts.has(b"AA"));
    fn inert(object: &Object) {
        match object {
            Object::Dictionary(d) => {
                for (key, value) in d {
                    // Resource names can legitimately be A/AA.
                    assert!(
                        ![b"URI".as_slice(), b"JS", b"JavaScript", b"OpenAction"]
                            .contains(&key.as_slice()),
                        "active key {key:?}"
                    );
                    inert(value);
                }
            }
            Object::Stream(s) => inert(&Object::Dictionary(s.dict.clone())),
            Object::Array(a) => {
                for v in a {
                    inert(v);
                }
            }
            _ => (),
        }
    }
    for object in selected.objects.values() {
        inert(object);
    }
}

#[test]
fn lookup_identity_cannot_silently_send_without_declared_local_payload() {
    use runtrell::{data::*, images::*, *};
    let reference = ImageReference::Workspace {
        namespace: Namespace {
            owner: RunHandle {
                tenant: "tenant".into(),
                id: "run".into(),
            },
            agent: "main".into(),
        },
        file: FileVersion {
            path: "input.pdf".into(),
            revision: 1,
            hash: content_digest(b"abc"),
            bytes: 3,
            media_type: None,
        },
        mime_type: "application/pdf".into(),
    };
    let request = ModelRequest {
        model: "model".into(),
        messages: vec![],
        tools: vec![],
        max_output: 10,
        metadata: serde_json::Value::Null,
        images: vec![],
        attachments: vec![Attachment::Stored(reference)],
    };
    let lookup = PreparedModelRequest::for_lookup(request).unwrap();
    assert_eq!(
        lookup.validate_for_send().unwrap_err(),
        Error::Invalid("MODEL_INPUT_NOT_PREPARED".into())
    );
}

#[test]
fn pdf_rejects_streams_expanding_beyond_the_view_budget() {
    let mut doc = lopdf::Document::load_mem(&pdf_with_nested_catalog_array(1)).unwrap();
    let mut stream = lopdf::Stream::new(lopdf::Dictionary::new(), vec![0; 17 * 1024 * 1024]);
    stream.compress().unwrap();
    let image = doc.add_object(stream);
    let page = *doc.get_pages().values().next().unwrap();
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", lopdf::Object::Reference(image));
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    assert!(bytes.len() < 1024 * 1024);
    assert_eq!(
        select_pdf(&bytes, None, 1, 1024 * 1024),
        Err(Error::RequestByteLimit)
    );
}

#[test]
fn pdf_rejects_object_stream_expanding_beyond_the_view_budget() {
    let mut doc = lopdf::Document::load_mem(&pdf_with_nested_catalog_array(1)).unwrap();
    let large = doc.add_object(lopdf::Object::string_literal(vec![b'x'; 17 * 1024 * 1024]));
    let page = *doc.get_pages().values().next().unwrap();
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("TestPayload", lopdf::Object::Reference(large));
    let mut bytes = Vec::new();
    doc.save_modern(&mut bytes).unwrap();
    assert!(bytes.windows(7).any(|window| window == b"/ObjStm"));
    assert!(bytes.len() < 1024 * 1024);
    assert_eq!(
        select_pdf(&bytes, None, 1, 1024 * 1024),
        Err(Error::RequestByteLimit)
    );
}

#[test]
fn pdf_loads_modern_object_streams_within_the_view_budget() {
    let mut doc = lopdf::Document::load_mem(&pdf_with_nested_catalog_array(1)).unwrap();
    let mut bytes = Vec::new();
    doc.save_modern(&mut bytes).unwrap();
    assert!(bytes.windows(7).any(|window| window == b"/ObjStm"));
    assert_eq!(select_pdf(&bytes, None, 1, 1024 * 1024), Ok((1, None)));
}

#[test]
fn pdf_shares_the_decode_budget_between_object_and_page_streams() {
    let mut doc = lopdf::Document::load_mem(&pdf_with_nested_catalog_array(1)).unwrap();
    let page = *doc.get_pages().values().next().unwrap();
    let payload = doc.add_object(lopdf::Object::string_literal(vec![b'x'; 9 * 1024 * 1024]));
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("TestPayload", lopdf::Object::Reference(payload));

    let mut object_only = Vec::new();
    doc.clone().save_modern(&mut object_only).unwrap();
    assert_eq!(
        select_pdf(&object_only, None, 1, 1024 * 1024),
        Ok((1, None))
    );

    let mut stream = lopdf::Stream::new(lopdf::Dictionary::new(), vec![b' '; 9 * 1024 * 1024]);
    stream.compress().unwrap();
    let contents = doc.add_object(stream);
    doc.get_dictionary_mut(page)
        .unwrap()
        .set("Contents", lopdf::Object::Reference(contents));
    let mut combined = Vec::new();
    doc.save_modern(&mut combined).unwrap();
    assert_eq!(
        select_pdf(&combined, None, 1, 1024 * 1024),
        Err(Error::RequestByteLimit)
    );
}

#[test]
fn pdf_rejects_cross_reference_stream_expanding_beyond_the_view_budget() {
    use std::io::Write;

    let mut bytes = pdf_with_nested_catalog_array(1);
    let xref_offset = bytes
        .windows(5)
        .position(|window| window == b"xref\n")
        .unwrap();
    bytes.truncate(xref_offset);
    let mut entries = vec![0; 17 * 1024 * 1024];
    for id in 1..=3 {
        let header = format!("{id} 0 obj");
        let offset = bytes
            .windows(header.len())
            .position(|window| window == header.as_bytes())
            .unwrap();
        let entry = &mut entries[id * 5..][..5];
        entry[0] = 1;
        entry[1..].copy_from_slice(&(offset as u32).to_be_bytes());
    }
    let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(&entries).unwrap();
    let encoded = encoder.finish().unwrap();
    write!(
        bytes,
        "4 0 obj\n<< /Type /XRef /Size 4 /Root 1 0 R /W [1 4 0] /Filter /FlateDecode /Length {} >>\nstream\n",
        encoded.len()
    )
    .unwrap();
    bytes.extend_from_slice(&encoded);
    write!(
        bytes,
        "\nendstream\nendobj\nstartxref\n{xref_offset}\n%%EOF"
    )
    .unwrap();

    assert!(bytes.len() < 1024 * 1024);
    assert_eq!(
        select_pdf(&bytes, None, 1, 1024 * 1024),
        Err(Error::RequestByteLimit)
    );
}

fn inherited_pdf(page_count: u32) -> Vec<u8> {
    use lopdf::{Document, Stream, dictionary};

    let mut doc = Document::with_version("1.7");
    let tree = doc.new_object_id();
    let branch = doc.new_object_id();
    let font =
        doc.add_object(dictionary! {"Type"=>"Font","Subtype"=>"Type1","BaseFont"=>"Helvetica"});
    let resources = doc.add_object(dictionary! {"Font"=>dictionary! {"F1"=>font}});
    let pages = (1..=page_count)
        .map(|number| {
            let content = doc.add_object(Stream::new(
                dictionary! {},
                format!("BT /F1 10 Tf (Page {number}) Tj ET").into_bytes(),
            ));
            doc.add_object(dictionary! {"Type"=>"Page","Parent"=>branch,"Contents"=>content})
                .into()
        })
        .collect::<Vec<_>>();
    doc.objects.insert(branch, dictionary! {"Type"=>"Pages","Parent"=>tree,"Kids"=>pages,"Count"=>page_count,"Resources"=>resources,"Rotate"=>90}.into());
    doc.objects.insert(tree, dictionary! {"Type"=>"Pages","Kids"=>vec![lopdf::Object::Reference(branch)],"Count"=>page_count,"MediaBox"=>vec![0.into(),0.into(),200.into(),100.into()]}.into());
    let catalog = doc.add_object(dictionary! {"Type"=>"Catalog","Pages"=>tree});
    doc.trailer.set("Root", catalog);
    let mut bytes = Vec::new();
    doc.save_to(&mut bytes).unwrap();
    bytes
}

#[test]
fn pdf_page_batch_preserves_nested_inheritance_and_shared_resources() {
    use runtrell::document_view::PdfPages;

    let bytes = inherited_pdf(3);
    let parsed = PdfPages::parse(&bytes, 100_000).unwrap();
    assert_eq!(parsed.page_count(), 3);
    let range = PageRange { first: 2, last: 3 };
    assert!(parsed.pages(Some(&range), 1).is_err());
    let pages = parsed.pages(Some(&range), 2).unwrap();
    assert_eq!(pages.len(), 2);
    for (number, selected) in (2..=3).zip(pages) {
        let selected = selected.unwrap();
        let range = PageRange {
            first: number,
            last: number,
        };
        assert_eq!(
            select_pdf(&bytes, Some(&range), 1, 100_000)
                .unwrap()
                .1
                .unwrap(),
            selected
        );
        let doc = lopdf::Document::load_mem(&selected).unwrap();
        let pages = doc.get_pages();
        assert_eq!(pages.len(), 1);
        let id = pages[&1];
        assert_eq!(
            doc.get_page_content(id).unwrap(),
            format!("BT /F1 10 Tf (Page {number}) Tj ET\n").as_bytes()
        );
        let page = doc.get_dictionary(id).unwrap();
        assert_eq!(page.get(b"Rotate").unwrap().as_i64().unwrap(), 90);
        assert_eq!(
            page.get(b"MediaBox").unwrap().as_array().unwrap()[2]
                .as_i64()
                .unwrap(),
            200
        );
        assert_eq!(
            doc.get_page_fonts(id).unwrap()[b"F1".as_slice()]
                .get(b"BaseFont")
                .unwrap()
                .as_name()
                .unwrap(),
            b"Helvetica"
        );
    }
}

#[test]
#[ignore = "release throughput benchmark"]
fn benchmark_pdf_pages_1000() {
    use runtrell::document_view::PdfPages;
    for count in [100, 300, 1_000] {
        let bytes = inherited_pdf(count);
        let start = std::time::Instant::now();
        let parsed = PdfPages::parse(&bytes, 16 * 1024 * 1024).unwrap();
        for page in parsed.pages(None, count).unwrap() {
            std::hint::black_box(page.unwrap());
        }
        eprintln!(
            "{count} pages in {:?} ({} input bytes)",
            start.elapsed(),
            bytes.len()
        );
    }
}

#[test]
fn pdf_page_batch_bounds_xref_work_by_reachable_objects() {
    use runtrell::document_view::PdfPages;

    let sizes = [2, 300].map(|count| {
        let bytes = inherited_pdf(count);
        let parsed = PdfPages::parse(&bytes, 100_000).unwrap();
        let range = PageRange {
            first: count,
            last: count,
        };
        let output = parsed
            .pages(Some(&range), 1)
            .unwrap()
            .next()
            .unwrap()
            .unwrap();
        let doc = lopdf::Document::load_mem(&output).unwrap();
        (
            doc.objects.len(),
            doc.trailer.get(b"Size").unwrap().as_i64().unwrap(),
        )
    });
    assert_eq!(sizes[0].0, sizes[1].0);
    for (objects, xref_size) in sizes {
        assert!(xref_size as usize <= 2 * objects + 2);
    }
}

#[tokio::test]
async fn pdf_rebuild_reuses_full_worker_reservation_until_output_is_dropped() {
    use runtrell::{
        data::*,
        images::*,
        memory::MemoryStore,
        preparation::{MemoryBudget, PreparedBytes},
        *,
    };
    use std::{num::NonZeroUsize, time::Duration};

    struct Allow;
    impl Policy for Allow {
        fn authorize(&self, _: &RunRecord, _: &str, _: &str) -> Result<()> {
            Ok(())
        }
    }

    let control = MemoryStore::default();
    let account = control
        .create_account("test", Amount::new(1000, 1000), None)
        .await
        .unwrap();
    let owner = control
        .start(RunSpec::new("test", "pdf-test", account, "prepare"))
        .await
        .unwrap();
    let run = control.get(&owner).await.unwrap();
    let access = Access::owner(Namespace {
        owner,
        agent: "main".into(),
    });
    let original = pdf_with_nested_catalog_array(1);
    let pages = PageRange { first: 1, last: 1 };
    let selected = select_pdf(&original, Some(&pages), 1, 1024 * 1024)
        .unwrap()
        .1
        .unwrap();
    let capacity =
        NonZeroUsize::new(original.len() * 8 + 16 * 1024 * 1024 + selected.len() * 2).unwrap();
    let budget = MemoryBudget::new(NonZeroUsize::MIN, capacity).unwrap();
    let store = DataStore::memory(StoragePolicy::default()).with_preparation_budget(budget.clone());
    let file = store
        .write(&access, "input.pdf", None, &original)
        .await
        .unwrap();
    let reference = ImageReference::PdfSelection {
        source: PdfSelectionSource::Workspace {
            namespace: access.namespace().clone(),
            file,
        },
        pages,
        bytes: selected.len() as u64,
        hash: content_digest(&selected),
    };
    let resolver = ImageResolver {
        store,
        accesses: vec![access],
        policy: Allow,
        limits: ImageLimits::default(),
    };

    let reservation = budget.reserve_memory(capacity).await.unwrap();
    let prepared = tokio::time::timeout(
        Duration::from_secs(60),
        resolver.read_reference_reserved(
            &run,
            &reference,
            "attachment.resolve",
            1024 * 1024,
            reservation,
        ),
    )
    .await
    .expect("rebuild must use the reservation already held")
    .unwrap();
    assert_eq!(prepared.as_slice(), selected);
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(NonZeroUsize::MIN)
        )))
        .is_pending()
    );
    let (bytes, mut reservation) = prepared.into_parts();
    let retained_weight = bytes.capacity();
    let retained = reservation
        .split_off(NonZeroUsize::new(retained_weight).unwrap())
        .unwrap();
    let cached = PreparedBytes::new(bytes, retained);
    drop(reservation);
    assert_eq!(cached.reservation().weight_bytes(), retained_weight);
    assert_eq!(cached.as_slice(), selected);
    assert!(
        futures_util::poll!(std::pin::pin!(tokio::task::unconstrained(
            budget.reserve_memory(capacity)
        )))
        .is_pending()
    );
    drop(cached);
    tokio::time::timeout(Duration::from_secs(60), budget.reserve_memory(capacity))
        .await
        .unwrap()
        .unwrap();
}

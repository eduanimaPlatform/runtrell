// SPDX-License-Identifier: Apache-2.0
use super::{
    BoundedPdfOutput, Error, MIN_PDF_DECODE_BYTES, PageRange, Result, disable_active_content,
    invalid_page_range, pdf_scan, validate_pdf_objects,
};
use lopdf::{Dictionary, Document, Object, ObjectId, dictionary};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;

const INHERITED: &[&[u8]] = &[b"Resources", b"MediaBox", b"CropBox", b"Rotate"];

/// A preflighted PDF that can produce bounded, sanitized page selections.
pub struct PdfPages {
    source: Document,
    pages: Vec<ObjectId>,
    max_bytes: usize,
    form: OnceLock<Result<Option<Form>>>,
}

impl PdfPages {
    /// Preflight the input, parse it once, and check the entire document's decode budget.
    /// The same byte limit applies to the input and each serialized selection.
    pub fn parse(bytes: &[u8], max_bytes: usize) -> Result<Self> {
        if bytes.len() > max_bytes {
            return Err(Error::Invalid("DOCUMENT_BYTES_LIMIT".into()));
        }
        let decode_limit = bytes.len().saturating_mul(4).max(MIN_PDF_DECODE_BYTES);
        let remaining = pdf_scan::preflight(bytes, decode_limit as u64)?;
        let source = Document::load_mem(bytes).map_err(|_| pdf_error())?;
        validate_pdf_objects(&source, remaining)?;
        // Avoid the page iterator's size hint, which reads untrusted /Count values.
        let mut pages = Vec::new();
        for page in source.page_iter() {
            pages.push(page);
        }
        if pages.is_empty() {
            return Err(Error::Invalid("DOCUMENT_PAGE_COUNT".into()));
        }
        Ok(Self {
            source,
            pages,
            max_bytes,
            form: OnceLock::new(),
        })
    }

    /// Return the number of physical pages.
    pub fn page_count(&self) -> u32 {
        self.pages.len() as u32
    }

    /// Yield one PDF per page in ascending order. Ranges are one-based and
    /// inclusive. With no range, select every page. The page limit applies
    /// to the entire iteration. Setup errors are returned before iteration;
    /// output errors are returned by the affected item.
    pub fn pages(
        &self,
        range: Option<&PageRange>,
        max_pages: u32,
    ) -> Result<impl ExactSizeIterator<Item = Result<Vec<u8>>> + '_> {
        let pages = self.range(range, max_pages)?;
        let form = self.form()?;
        Ok(pages.iter().map(move |id| self.extract(&[*id], form)))
    }

    fn range(&self, range: Option<&PageRange>, max_pages: u32) -> Result<&[ObjectId]> {
        let all = PageRange {
            first: 1,
            last: self.page_count(),
        };
        let range = range.unwrap_or(&all);
        range.validate().map_err(|_| invalid_page_range())?;
        if range.last > self.page_count() || range.last - range.first + 1 > max_pages {
            return Err(invalid_page_range());
        }
        Ok(&self.pages[range.first as usize - 1..range.last as usize])
    }

    fn form(&self) -> Result<Option<&Form>> {
        self.form
            .get_or_init(|| Form::read(&self.source))
            .as_ref()
            .map(Option::as_ref)
            .map_err(Clone::clone)
    }

    fn extract(&self, pages: &[ObjectId], form: Option<&Form>) -> Result<Vec<u8>> {
        let mut doc = self.build(pages, form)?;
        let mut output = BoundedPdfOutput {
            bytes: Vec::new(),
            limit: self.max_bytes,
            exceeded: false,
        };
        doc.save_to(&mut output).map_err(|_| {
            if output.exceeded {
                Error::RequestByteLimit
            } else {
                Error::Invalid("DOCUMENT_PDF_OUTPUT".into())
            }
        })?;
        Ok(output.bytes)
    }

    fn build(&self, pages: &[ObjectId], form: Option<&Form>) -> Result<Document> {
        let source = &self.source;
        let root = source
            .trailer
            .get(b"Root")
            .and_then(Object::as_reference)
            .map_err(|_| pdf_error())?;
        let catalog = source.catalog().map_err(|_| pdf_error())?;
        let tree = catalog
            .get(b"Pages")
            .and_then(Object::as_reference)
            .map_err(|_| pdf_error())?;
        let mut overrides = BTreeMap::new();
        let mut output_catalog = dictionary! {"Type"=>"Catalog","Pages"=>tree};
        if let Ok(properties) = catalog.get(b"OCProperties") {
            output_catalog.set("OCProperties", properties.clone());
        }

        let mut widgets = BTreeSet::new();
        for id in pages {
            let mut page = source.get_dictionary(*id).map_err(|_| pdf_error())?.clone();
            if let Some(annots) = page
                .get(b"Annots")
                .ok()
                .and_then(|value| source.dereference(value).ok())
                .and_then(|(_, value)| value.as_array().ok())
            {
                widgets.extend(annots.iter().filter_map(|annot| annot.as_reference().ok()));
            }
            inherit(source, &mut page)?;
            page.set("Parent", tree);
            page.remove(b"AA");
            page.remove(b"Metadata");
            overrides.insert(*id, page.into());
        }
        if let Some(form) = form {
            output_catalog.set("AcroForm", form.select(&widgets, &mut overrides));
        }
        overrides.insert(root, output_catalog.into());
        overrides.insert(
            tree,
            dictionary! {
                "Type"=>"Pages",
                "Kids"=>pages.iter().copied().map(Object::Reference).collect::<Vec<_>>(),
                "Count"=>pages.len() as u32,
            }
            .into(),
        );

        let mut output = Document::with_version(source.version.clone());
        output.reference_table.cross_reference_type = source.reference_table.cross_reference_type;
        output.trailer.set("Root", root);
        let mut pending = vec![root];
        let mut visited = BTreeSet::new();
        while let Some(id) = pending.pop() {
            if !visited.insert(id) {
                continue;
            }
            let mut object = if let Some(object) = overrides.remove(&id) {
                object
            } else {
                let Some(object) = source.objects.get(&id) else {
                    continue;
                };
                if object.type_name().is_ok_and(|kind| {
                    matches!(
                        kind,
                        b"Page" | b"Pages" | b"Catalog" | b"ObjStm" | b"XRef" | b"Linearized"
                    )
                }) || form.is_some_and(|form| form.by_id.contains_key(&id))
                {
                    // References to excluded pages and fields resolve to null.
                    continue;
                }
                object.clone()
            };
            disable_active_content(&mut object);
            visit_references(&mut object, &mut |reference| {
                pending.push(reference);
                Some(reference)
            });
            output.max_id = output.max_id.max(id.0);
            output.objects.insert(id, object);
        }
        compact_references(&mut output);
        Ok(output)
    }
}

fn pdf_error() -> Error {
    Error::Invalid("DOCUMENT_PDF".into())
}

fn inherit(source: &Document, page: &mut Dictionary) -> Result<()> {
    let mut parent = page.get(b"Parent").and_then(Object::as_reference).ok();
    let mut visited = BTreeSet::new();
    while let Some(id) = parent {
        if INHERITED.iter().all(|key| page.has(key)) {
            break;
        }
        if !visited.insert(id) {
            return Err(pdf_error());
        }
        let ancestor = source.get_dictionary(id).map_err(|_| pdf_error())?;
        for &key in INHERITED {
            if !page.has(key)
                && let Ok(value) = ancestor.get(key)
            {
                page.set(key, value.clone());
            }
        }
        parent = ancestor.get(b"Parent").and_then(Object::as_reference).ok();
    }
    Ok(())
}

fn visit_references(object: &mut Object, visit: &mut impl FnMut(ObjectId) -> Option<ObjectId>) {
    match object {
        Object::Reference(id) => *object = visit(*id).map_or(Object::Null, Object::Reference),
        Object::Array(items) => {
            for item in items {
                visit_references(item, visit);
            }
        }
        Object::Dictionary(dict) => {
            for (_, value) in dict.iter_mut() {
                visit_references(value, visit);
            }
        }
        Object::Stream(stream) => {
            for (_, value) in stream.dict.iter_mut() {
                visit_references(value, visit);
            }
        }
        _ => {}
    }
}

fn compact_references(doc: &mut Document) {
    // lopdf scans every ID up to max_id when writing cross references.
    // Keep dense inputs' IDs and compact sparse selections before writing.
    let sparse = doc.max_id as usize > 2 * doc.objects.len();
    let ids: BTreeMap<_, _> = doc
        .objects
        .keys()
        .copied()
        .zip(1..)
        .map(|(old, number)| (old, if sparse { (number, 0) } else { old }))
        .collect();
    let mut remap = |id| ids.get(&id).copied();
    for (_, value) in doc.trailer.iter_mut() {
        visit_references(value, &mut remap);
    }
    if sparse {
        doc.max_id = doc.objects.len() as u32;
        doc.objects = std::mem::take(&mut doc.objects)
            .into_iter()
            .map(|(id, mut object)| {
                visit_references(&mut object, &mut remap);
                (ids[&id], object)
            })
            .collect();
    } else {
        for object in doc.objects.values_mut() {
            visit_references(object, &mut remap);
        }
    }
}

fn form_error() -> Error {
    Error::Invalid("DOCUMENT_FORM".into())
}

struct Field {
    parents: Vec<(Option<usize>, usize)>,
    height: Option<usize>,
    id: Option<ObjectId>,
    dictionary: Dictionary,
}

struct Form {
    defaults: Dictionary,
    fields: Vec<Field>,
    by_id: BTreeMap<ObjectId, usize>,
}

impl Form {
    fn read(doc: &Document) -> Result<Option<Self>> {
        let Ok(object) = doc.catalog().and_then(|catalog| catalog.get(b"AcroForm")) else {
            return Ok(None);
        };
        let dict = doc
            .dereference(object)
            .and_then(|(_, obj)| obj.as_dict())
            .map_err(|_| form_error())?;
        if dict.has(b"XFA") {
            return Err(Error::Unsupported("document_xfa".into()));
        }
        let mut form = Self {
            defaults: Dictionary::new(),
            fields: Vec::new(),
            by_id: BTreeMap::new(),
        };
        for key in [b"DR".as_slice(), b"DA", b"NeedAppearances", b"Q"] {
            if let Ok(value) = dict.get(key) {
                form.defaults.set(key, value.clone());
            }
        }
        let fields = dict
            .get(b"Fields")
            .and_then(Object::as_array)
            .map_err(|_| form_error())?;
        for (position, field) in fields.iter().enumerate() {
            form.index(doc, field, (None, position), 0)?;
        }
        Ok(Some(form))
    }

    // Index indirect fields once. Multiple links cannot make a small source
    // expand into exponentially many entries. Retain the original depth limit
    // even when a shared field is first encountered on a shorter path.
    fn index(
        &mut self,
        doc: &Document,
        object: &Object,
        parent: (Option<usize>, usize),
        depth: usize,
    ) -> Result<usize> {
        let depth_error = || Error::Invalid("DOCUMENT_FORM_DEPTH".into());
        if depth > 64 {
            return Err(depth_error());
        }
        let id = object.as_reference().ok();
        if let Some(index) = id.and_then(|id| self.by_id.get(&id).copied()) {
            let field = &mut self.fields[index];
            let height = field.height.ok_or_else(depth_error)?;
            if depth + height > 64 {
                return Err(depth_error());
            }
            field.parents.push(parent);
            return Ok(height);
        }
        let dict = doc
            .dereference(object)
            .and_then(|(_, obj)| obj.as_dict())
            .map_err(|_| form_error())?;
        let index = self.fields.len();
        let dictionary = dict
            .iter()
            .filter(|(key, _)| key.as_slice() != b"AA")
            .map(|(key, value)| {
                (
                    key.clone(),
                    if key.as_slice() == b"Kids" {
                        Object::Array(Vec::new())
                    } else {
                        value.clone()
                    },
                )
            })
            .collect();
        self.fields.push(Field {
            parents: vec![parent],
            height: None,
            id,
            dictionary,
        });
        if let Some(id) = id {
            self.by_id.insert(id, index);
        }
        let mut height = 0;
        if let Ok(kids) = dict.get(b"Kids") {
            for (position, child) in kids
                .as_array()
                .map_err(|_| form_error())?
                .iter()
                .enumerate()
            {
                height =
                    height.max(1 + self.index(doc, child, (Some(index), position), depth + 1)?);
            }
        }
        self.fields[index].height = Some(height);
        Ok(height)
    }

    fn select(
        &self,
        widgets: &BTreeSet<ObjectId>,
        overrides: &mut BTreeMap<ObjectId, Object>,
    ) -> Dictionary {
        let mut pending: Vec<_> = widgets
            .iter()
            .filter_map(|id| self.by_id.get(id).copied())
            .collect();
        let mut retained = BTreeSet::new();
        let mut children = BTreeMap::<_, BTreeMap<_, _>>::new();
        while let Some(index) = pending.pop() {
            if !retained.insert(index) {
                continue;
            }
            for &(parent, position) in &self.fields[index].parents {
                children.entry(parent).or_default().insert(position, index);
                pending.extend(parent);
            }
        }
        let mut form = self.defaults.clone();
        let fields: Vec<_> = children
            .get(&None)
            .into_iter()
            .flat_map(BTreeMap::values)
            .map(|&index| self.copy_field(index, &children, overrides))
            .collect();
        form.set("Fields", fields);
        form
    }

    fn copy_field(
        &self,
        index: usize,
        children: &BTreeMap<Option<usize>, BTreeMap<usize, usize>>,
        overrides: &mut BTreeMap<ObjectId, Object>,
    ) -> Object {
        let field = &self.fields[index];
        if let Some(id) = field.id
            && overrides.contains_key(&id)
        {
            return Object::Reference(id);
        }
        let mut dict = field.dictionary.clone();
        if let Some(kids) = children.get(&Some(index)) {
            let kids: Vec<_> = kids
                .values()
                .map(|&child| self.copy_field(child, children, overrides))
                .collect();
            dict.set("Kids", kids);
        }
        if let Some(id) = field.id {
            overrides.insert(id, dict.into());
            Object::Reference(id)
        } else {
            dict.into()
        }
    }
}

/// Inspect the page count, or return a single PDF containing the selected range.
pub fn select_pdf(
    bytes: &[u8],
    range: Option<&PageRange>,
    max_pages: u32,
    max_bytes: usize,
) -> Result<(u32, Option<Vec<u8>>)> {
    let parsed = PdfPages::parse(bytes, max_bytes)?;
    let selected = range
        .map(|range| parsed.extract(parsed.range(Some(range), max_pages)?, parsed.form()?))
        .transpose()?;
    Ok((parsed.page_count(), selected))
}

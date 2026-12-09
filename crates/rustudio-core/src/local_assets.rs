//! Durable storage and authorized publication of content created by the local importer.
//! RBXL/RBXM keep their standard format; imported payloads live in the per-user
//! data directory (browser storage on Web). A file containing local URIs must
//! travel with that store, or be published before it is portable.
use std::collections::{BTreeMap, HashMap};
use rbx_dom_weak::{ustr, WeakDom};
use rbx_dom_weak::types::{Content, ContentId, Ref, Variant};
use rustudio_account::{CloudApi, CloudOrigin, CreatorKind, SaveOutcome, VersionType};
use rustudio_account::cloud::AssetUploadRequest;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

#[cfg(all(test, not(target_arch = "wasm32")))]
std::thread_local! { static TEST_STORE: std::cell::RefCell<Option<std::path::PathBuf>> = const { std::cell::RefCell::new(None) }; }

const PREFIX: &str = "rbxtemp://rustudio/import/sha256/";

fn digest(bytes: &[u8]) -> String { format!("{:x}", Sha256::digest(bytes)) }

pub(crate) fn import_uri(slot: &str, bytes: &[u8]) -> String {
    format!("{PREFIX}{}/{slot}", digest(bytes))
}

fn import_key(uri: &str) -> Option<&str> {
    let (key, slot) = uri.strip_prefix(PREFIX)?.split_once('/')?;
    (key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()) && !slot.is_empty()
        && !slot.contains('/') && !slot.contains('\\')).then_some(key)
}

#[cfg(not(target_arch = "wasm32"))]
fn path(key: &str) -> std::path::PathBuf {
    #[cfg(test)]
    if let Some(root) = TEST_STORE.with(|r| r.borrow().clone()) { return root.join(key); }
    crate::paths::data().join("rustudio/imported-assets").join(key)
}

#[cfg(not(target_arch = "wasm32"))]
fn read(key: &str) -> Result<Option<Vec<u8>>, String> {
    match std::fs::read(path(key)) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(format!("Could not read imported asset store: {e}")),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn write(key: &str, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let dest = path(key);
    std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
    let temp = dest.with_extension(format!("{}.{}.tmp", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
    let result = (|| -> std::io::Result<()> {
        let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(&temp)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        std::fs::rename(&temp, &dest)?;
        Ok(())
    })();
    if result.is_err() { let _ = std::fs::remove_file(&temp); }
    result.map_err(|e| format!("Could not persist imported asset: {e}"))
}

#[cfg(target_arch = "wasm32")]
fn storage() -> Result<web_sys::Storage, String> {
    web_sys::window().and_then(|w| w.local_storage().ok().flatten())
        .ok_or_else(|| "Browser persistent storage is unavailable".into())
}
#[cfg(target_arch = "wasm32")]
fn read(key: &str) -> Result<Option<Vec<u8>>, String> {
    storage()?.get_item(&format!("rustudio-imported-{key}"))
        .map_err(|_| "Could not read browser asset storage".to_owned())?
        .map(|s| serde_json::from_str(&s).map_err(|e| e.to_string())).transpose()
}
#[cfg(target_arch = "wasm32")]
fn write(key: &str, bytes: &[u8]) -> Result<(), String> {
    storage()?.set_item(&format!("rustudio-imported-{key}"), &serde_json::to_string(bytes).map_err(|e| e.to_string())?)
        .map_err(|_| "Could not persist asset in browser storage (quota or access)".into())
}

pub(crate) fn load_import(uri: &str) -> Result<Vec<u8>, String> {
    let key = import_key(uri).ok_or("Not a persistent import URI")?;
    let bytes = read(&format!("payload-{key}"))?.ok_or_else(|| format!("Imported asset missing: {uri}"))?;
    if digest(&bytes) != key { return Err(format!("Imported asset has incorrect checksum: {uri}")); }
    Ok(bytes)
}

fn uri(value: &Variant) -> Option<&str> {
    match value {
        Variant::Content(c) => c.as_uri(),
        Variant::ContentId(c) => Some(c.as_str()),
        _ => None,
    }
}

pub(crate) fn persist_imports(dom: &WeakDom) -> Result<(), String> {
    let mut seen = std::collections::HashSet::new();
    for inst in dom.descendants() {
        for value in inst.properties.values() {
            let Some(source) = uri(value) else { continue; };
            let Some(key) = import_key(source) else { continue; };
            if !seen.insert(key) { continue; }
            let bytes = crate::assets::generated(source).ok_or_else(|| format!("Imported asset unavailable: {source}"))?;
            if digest(&bytes) != key { return Err(format!("Imported asset checksum mismatch: {source}")); }
            if load_import(source).is_err() { write(&format!("payload-{key}"), &bytes)?; }
            // Verify the durable copy, not the in-memory registry.
            load_import(source)?;
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind { Image, Audio }
impl Kind {
    fn api_type(self) -> &'static str { match self { Self::Image => "Decal", Self::Audio => "Audio" } }
}

fn kind(class: &str, property: &str) -> Result<Kind, String> {
    match property {
        "SoundId" | "AudioContent" | "Asset" if matches!(class, "Sound" | "AudioPlayer") => Ok(Kind::Audio),
        "Texture" | "TextureId" | "TextureID" | "TextureContent" | "Image" | "ImageContent"
        | "ColorMap" | "ColorMapContent" | "NormalMap" | "NormalMapContent"
        | "RoughnessMap" | "RoughnessMapContent" | "MetalnessMap" | "MetalnessMapContent"
        | "EmissiveMask" | "EmissiveMaskContent" | "HoverImage" | "HoverImageContent"
        | "PressedImage" | "PressedImageContent" | "ShirtTemplate" | "ShirtTemplateContent"
        | "PantsTemplate" | "PantsTemplateContent" | "Graphic" => Ok(Kind::Image),
        // The existing upload API accepts OBJ/FBX/GLTF as Model, not raw
        // Roblox mesh bytes as MeshContent. A Model id is not a Mesh id.
        _ => Err(format!("No verified upload contract for local {class}.{property}; publish that resource separately and assign its remote content ID")),
    }
}

fn collect(dom: &WeakDom, roots: &[Ref]) -> Result<BTreeMap<String, Kind>, String> {
    let mut out = BTreeMap::new();
    for &root in roots {
        for inst in dom.descendants_of(root) {
            for (prop, value) in &inst.properties {
                let Some(source) = uri(value) else { continue; };
                if !source.starts_with("rbxtemp://") { continue; }
                let name = prop.as_str();
                let twins = if name.ends_with("Content") { crate::doc::content_legacy_names(name) }
                    else { crate::doc::content_twin(name).into_iter().collect() };
                for twin in twins {
                    if let Some(other) = inst.properties.get(&ustr(twin)).and_then(uri) {
                        if other != source { return Err(format!("Conflicting local asset aliases on {}.{}", inst.name, name)); }
                    }
                }
                let typ = kind(inst.class.as_str(), prop.as_str())?;
                if let Some(old) = out.insert(source.to_owned(), typ) {
                    if old != typ { return Err(format!("Local asset used as conflicting types: {source}")); }
                }
            }
        }
    }
    Ok(out)
}

/// Cheap preflight for the confirmation dialog; the worker validates and reads
/// the actual payloads again from the submitted snapshot before uploading.
pub fn pending_uris(doc: &crate::doc::Document) -> Vec<String> {
    let mut out = std::collections::BTreeSet::new();
    for root in doc.save_roots() {
        for inst in doc.dom.descendants_of(root) {
            if let Some(content) = crate::doc::decal_texture_content(inst) {
                if let Some(s) = content.as_uri().filter(|s| s.starts_with("rbxtemp://")) { out.insert(s.to_owned()); }
            }
            for (prop, value) in &inst.properties {
                if matches!(inst.class.as_str(), "Decal" | "Texture") && crate::doc::DECAL_TEXTURE_NAMES.contains(&prop.as_str()) { continue; }
                if let Some(s) = uri(value).filter(|s| s.starts_with("rbxtemp://")) { out.insert(s.to_owned()); }
            }
        }
    }
    out.into_iter().collect()
}

struct Dependency { kind: Kind, source_digest: String, bytes: Vec<u8>, sources: Vec<String>, filename: &'static str, mime: &'static str }

fn prepare(dom: &WeakDom, roots: &[Ref]) -> Result<Vec<Dependency>, String> {
    use image::ImageEncoder;
    let mut grouped = BTreeMap::<(Kind, String), Dependency>::new();
    for (source, kind) in collect(dom, roots)? {
        let raw = crate::assets::generated(&source).ok_or_else(|| format!("Local asset bytes missing: {source}; reimport the original file"))?;
        if let Some(key) = import_key(&source) {
            if digest(&raw) != key { return Err(format!("Imported asset checksum mismatch: {source}")); }
        }
        let (bytes, filename, mime) = match kind {
            Kind::Image => {
                // Decode using the importer's real supported formats and encode
                // PNG, rather than mislabel DDS/TGA/etc. as a PNG upload.
                let (img, _) = crate::texture::decode_with_orig_size(&raw, u32::MAX)?;
                let mut png = Vec::new();
                image::codecs::png::PngEncoder::new(&mut png).write_image(&img.pixels, img.width, img.height, image::ExtendedColorType::Rgba8).map_err(|e| e.to_string())?;
                (png, "image.png", "image/png")
            }
            Kind::Audio => {
                let (filename, mime) = if raw.starts_with(b"OggS") { ("sound.ogg", "audio/ogg") }
                    else if raw.starts_with(b"fLaC") { ("sound.flac", "audio/flac") }
                    else if raw.starts_with(b"RIFF") && raw.get(8..12) == Some(b"WAVE".as_slice()) { ("sound.wav", "audio/wav") }
                    else if raw.starts_with(b"ID3") || raw.get(0..2).is_some_and(|b| b[0] == 0xff && b[1] & 0xe0 == 0xe0) { ("sound.mp3", "audio/mpeg") }
                    else { return Err(format!("Unsupported audio payload: {source}")); };
                ((*raw).clone(), filename, mime)
            }
        };
        // Hash original bytes and type (not only converted pixels), as changing
        // the import invalidates the old mapping. All uses of the same content
        // and type share an upload within this destination.
        let source_digest = digest(&raw);
        let key = (kind, source_digest.clone());
        grouped.entry(key).or_insert_with(|| Dependency { kind, source_digest, bytes, sources: Vec::new(), filename, mime }).sources.push(source);
    }
    Ok(grouped.into_values().collect())
}

#[derive(Serialize, Deserialize)]
struct Record {
    asset_id: u64,
    image_id: Option<u64>,
    #[serde(default)]
    usable_ids: Vec<u64>,
    #[serde(default)]
    grant_pending: bool,
}

fn ledger_key(origin: &CloudOrigin, dep: &Dependency) -> String {
    // Key includes owner, destination and type; imported URI hash is verified
    // from actual bytes in prepare, and the upload bytes are also fingerprinted.
    let mut hash = Sha256::new();
    hash.update(&dep.bytes);
    hash.update(dep.source_digest.as_bytes());
    format!("upload-{}-{}-{}-{}-{:x}", origin.creator_type.as_str(), origin.creator_id, origin.universe_id, dep.kind.api_type(), hash.finalize())
}

fn read_record(key: &str) -> Result<Option<Record>, String> {
    read(key)?.map(|b| serde_json::from_slice(&b).map_err(|e| format!("Invalid upload journal: {e}"))).transpose()
}
fn record(key: &str, result: &Record) -> Result<(), String> {
    write(key, &serde_json::to_vec(result).map_err(|e| e.to_string())?)
}

// A pending record is created BEFORE a network request. An unknown outcome
// cannot be blindly retried; keep the journal for manual reconciliation.
#[cfg(not(target_arch = "wasm32"))]
fn claim(key: &str) -> Result<(), String> {
    use std::io::Write;
    let dest = path(key);
    std::fs::create_dir_all(dest.parent().unwrap()).map_err(|e| e.to_string())?;
    let mut file = std::fs::OpenOptions::new().create_new(true).write(true).open(dest)
        .map_err(|e| format!("Could not reserve upload journal {key}: {e}"))?;
    file.write_all(b"{\"asset_id\":0,\"image_id\":null}").and_then(|_| file.sync_all()).map_err(|e| e.to_string())
}
#[cfg(target_arch = "wasm32")]
fn claim(key: &str) -> Result<(), String> {
    if read(key)?.is_some() { return Err("Upload already reserved; reconcile before retry".into()); }
    record(key, &Record { asset_id: 0, image_id: None, usable_ids: Vec::new(), grant_pending: false })
}

fn group(api: &CloudApi, origin: &CloudOrigin) -> Result<Option<u64>, String> {
    if origin.creator_id == 0 || origin.universe_id == 0 || api.session.profile.id == 0 {
        return Err("Could not verify the Roblox destination owner/account".into());
    }
    match origin.creator_type {
        CreatorKind::Group => Ok(Some(origin.creator_id)),
        CreatorKind::User if origin.creator_id == api.session.profile.id => Ok(None),
        CreatorKind::User => Err("Cannot upload local assets to another user's experience".into()),
    }
}

fn request<'a>(dep: &'a Dependency, group_id: Option<u64>) -> AssetUploadRequest<'a> {
    AssetUploadRequest { asset_type: dep.kind.api_type(), display_name: dep.filename,
        description: "Imported through RusTudio", group_id, asset_id: None,
        expected_price: Some(0), filename: dep.filename, mime: dep.mime,
        bytes: &dep.bytes, resolve_image_id: dep.kind == Kind::Image }
}

fn confirmed_image_id(raw: &[u8], wrapper: u64) -> Result<u64, String> {
    use std::io::Read;
    let inflated;
    let raw = if raw.starts_with(&[0x1f, 0x8b]) {
        let mut decoded = Vec::new();
        flate2::read::GzDecoder::new(raw).take(1024 * 1024 + 1).read_to_end(&mut decoded).map_err(|e| e.to_string())?;
        inflated = decoded;
        inflated.as_slice()
    } else { raw };
    let target = crate::assets::decal_xml_image(raw).map_err(|e| format!("Invalid uploaded Decal wrapper: {e:?}"))?;
    if target.id == wrapper || target.version.is_some() { return Err("Ambiguous uploaded Decal image reference".into()); }
    Ok(target.id)
}

fn image_id(dep: &Dependency, r: &Record) -> Option<u64> {
    if dep.kind == Kind::Image { r.image_id.filter(|&id| id != 0 && id != r.asset_id) }
    else { Some(r.asset_id).filter(|&id| id != 0) }
}

pub type Remap = HashMap<String, String>;

fn finish_dependency(dep: &Dependency, result: &Record, remap: &mut Remap) -> Result<(), String> {
    let id = image_id(dep, result).ok_or_else(|| format!("Asset {} was created but its Image ID is not confirmed; retry resolution, not upload", result.asset_id))?;
    for source in &dep.sources { remap.insert(source.clone(), format!("rbxassetid://{id}")); }
    Ok(())
}

fn replacement(value: &Variant, map: &Remap) -> Option<Variant> {
    let target = map.get(uri(value)?)?;
    match value {
        Variant::Content(_) => Some(Variant::Content(Content::from_uri(target.as_str()))),
        Variant::ContentId(_) => Some(Variant::ContentId(ContentId::from(target.as_str()))),
        _ => None,
    }
}

fn remap_snapshot(dom: &mut WeakDom, roots: &[Ref], map: &Remap) -> Result<(), String> {
    let ids: Vec<_> = roots.iter().flat_map(|&r| dom.descendants_of(r).map(|i| i.referent())).collect();
    for id in ids {
        if let Some(inst) = dom.get_by_ref_mut(id) {
            for value in inst.properties.values_mut() {
                if let Some(new) = replacement(value, map) { *value = new; }
            }
        }
    }
    if !collect(dom, roots)?.is_empty() { return Err("Unresolved local asset references remain; place not sent".into()); }
    Ok(())
}

/// Apply confirmed remote references as a single undoable edit only after the
/// original document/revision has been checked by the owner thread.
pub fn remap_document(doc: &mut crate::doc::Document, map: &Remap) {
    let mut edits = Vec::new();
    for root in doc.save_roots() {
        for inst in doc.dom.descendants_of(root) {
            if let Some(content) = crate::doc::decal_texture_content(inst) {
                if let Some(new) = replacement(&Variant::Content(content), map) {
                    edits.push((inst.referent(), ustr("TextureContent"), new));
                }
            }
            for (prop, value) in &inst.properties {
                if matches!(inst.class.as_str(), "Decal" | "Texture") && crate::doc::DECAL_TEXTURE_NAMES.contains(&prop.as_str()) { continue; }
                if let Some(new) = replacement(value, map) { edits.push((inst.referent(), *prop, new)); }
            }
        }
    }
    if !edits.is_empty() { doc.set_props("Resolve published local assets", edits, None); }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn publish(api: &CloudApi, origin: &CloudOrigin, dom: &mut WeakDom, roots: &[Ref], approved: bool, cancel: &std::sync::atomic::AtomicBool, mut progress: impl FnMut(String)) -> Result<Remap, String> {
    let dependencies = prepare(dom, roots)?;
    if dependencies.is_empty() { return Ok(Remap::new()); }
    if !approved { return Err("Local asset uploads require confirmation".into()); }
    let group_id = group(api, origin)?;
    let mut map = Remap::new();
    for (i, dep) in dependencies.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset upload cancelled; confirmed results retained".into()); }
        progress(format!("Preparing local asset {}/{} for {}", i+1, dependencies.len(), origin.creator_label()));
        let key = ledger_key(origin, dep);
        let mut result = match read_record(&key)? {
            Some(r) if r.asset_id > 0 => r,
            Some(_) => return Err(format!("Previous upload outcome unknown: {key}; reconcile with Roblox before retrying")),
            None => {
                claim(&key)?;
                let uploaded = api.upload_asset_ex_once(&request(dep, group_id)).map_err(|e| format!("{e}; upload journal {key} retained"))?;
                let r = Record { asset_id: uploaded.asset_id, image_id: None, usable_ids: Vec::new(), grant_pending: false };
                record(&key, &r).map_err(|e| format!("Roblox created asset {}, but journal update failed: {e}; reconcile {key} before retrying", r.asset_id))?;
                r
            }
        };
        if dep.kind == Kind::Image && image_id(dep, &result).is_none() {
            let (wrapper, _) = api.download(result.asset_id, None).map_err(|e| e.0)?;
            let image = confirmed_image_id(&wrapper, result.asset_id)?;
            let (bytes, _) = api.download(image, None).map_err(|e| e.0)?;
            if !crate::texture::is_supported_image(&bytes) { return Err("Uploaded Decal target is not a verified image; moderation or conversion may still be pending".into()); }
            result.image_id = Some(image);
            record(&key, &result)?;
        }
        let id = image_id(dep, &result).ok_or_else(|| format!("Image ID for Decal {} is pending or unavailable", result.asset_id))?;
        if result.grant_pending { return Err(format!("Previous grant outcome unknown: {key}; reconcile with Roblox before retrying")); }
        let ids: Vec<_> = [result.asset_id, id].into_iter().filter(|id| !result.usable_ids.contains(id)).collect();
        if !ids.is_empty() {
            if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset permission grant cancelled".into()); }
            result.grant_pending = true;
            record(&key, &result)?;
            let report = api.grant_universe_asset_permissions_report(origin.universe_id, &ids, Some(cancel)).map_err(|e| e.0)?;
            result.usable_ids.extend(report.usable_ids());
            result.usable_ids.sort_unstable();
            result.usable_ids.dedup();
            result.grant_pending = report.results.values().any(|s| matches!(s, rustudio_account::permissions::GrantStatus::Unknown(_)));
            record(&key, &result)?;
            report.require_all().map_err(|e| e.0)?;
        }
        finish_dependency(dep, &result, &mut map)?;
    }
    if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset upload cancelled; confirmed results retained".into()); }
    remap_snapshot(dom, roots, &map)?;
    Ok(map)
}

#[cfg(target_arch = "wasm32")]
pub async fn publish(api: &CloudApi, origin: &CloudOrigin, dom: &mut WeakDom, roots: &[Ref], approved: bool, cancel: &std::sync::atomic::AtomicBool, mut progress: impl FnMut(String)) -> Result<Remap, String> {
    let dependencies = prepare(dom, roots)?;
    if dependencies.is_empty() { return Ok(Remap::new()); }
    if !approved { return Err("Local asset uploads require confirmation".into()); }
    let group_id = group(api, origin)?;
    let mut map = Remap::new();
    for (i, dep) in dependencies.iter().enumerate() {
        if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset upload cancelled; confirmed results retained".into()); }
        progress(format!("Preparing local asset {}/{} for {}", i+1, dependencies.len(), origin.creator_label()));
        let key = ledger_key(origin, dep);
        let mut result = match read_record(&key)? {
            Some(r) if r.asset_id > 0 => r,
            Some(_) => return Err(format!("Previous upload outcome unknown: {key}; reconcile with Roblox before retrying")),
            None => {
                claim(&key)?;
                let uploaded = api.upload_asset_ex_once_async(&request(dep, group_id)).await.map_err(|e| format!("{e}; upload journal {key} retained"))?;
                let r = Record { asset_id: uploaded.asset_id, image_id: None, usable_ids: Vec::new(), grant_pending: false };
                record(&key, &r).map_err(|e| format!("Roblox created asset {}, but journal update failed: {e}; reconcile {key} before retrying", r.asset_id))?;
                r
            }
        };
        if dep.kind == Kind::Image && image_id(dep, &result).is_none() {
            let (wrapper, _) = api.download_place_async(result.asset_id, None).await.map_err(|e| e.0)?;
            let image = confirmed_image_id(&wrapper, result.asset_id)?;
            let (bytes, _) = api.download_place_async(image, None).await.map_err(|e| e.0)?;
            if !crate::texture::is_supported_image(&bytes) { return Err("Uploaded Decal target is not a verified image; moderation or conversion may still be pending".into()); }
            result.image_id = Some(image);
            record(&key, &result)?;
        }
        let id = image_id(dep, &result).ok_or_else(|| format!("Image ID for Decal {} is pending or unavailable", result.asset_id))?;
        if result.grant_pending { return Err(format!("Previous grant outcome unknown: {key}; reconcile with Roblox before retrying")); }
        let ids: Vec<_> = [result.asset_id, id].into_iter().filter(|id| !result.usable_ids.contains(id)).collect();
        if !ids.is_empty() {
            if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset permission grant cancelled".into()); }
            result.grant_pending = true;
            record(&key, &result)?;
            let report = api.grant_universe_asset_permissions_async_report(origin.universe_id, &ids, Some(cancel)).await.map_err(|e| e.0)?;
            result.usable_ids.extend(report.usable_ids());
            result.usable_ids.sort_unstable();
            result.usable_ids.dedup();
            result.grant_pending = report.results.values().any(|s| matches!(s, rustudio_account::permissions::GrantStatus::Unknown(_)));
            record(&key, &result)?;
            report.require_all().map_err(|e| e.0)?;
        }
        finish_dependency(dep, &result, &mut map)?;
    }
    if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset upload cancelled; confirmed results retained".into()); }
    remap_snapshot(dom, roots, &map)?;
    Ok(map)
}

fn place_bytes(dom: &WeakDom, roots: &[Ref]) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    crate::doc::binary_to_writer_with_serializer(&mut bytes, dom, roots,
        crate::doc::binary_serializer().compression_type(rbx_binary::CompressionType::Zstd))
        .map_err(|err| format!("Could not encode the place: {err}"))?;
    Ok(bytes)
}

/// The desktop and Web place workers use this same sequence: dependencies,
/// verified remapping, canonical serialization, then the actual place request.
#[cfg(not(target_arch = "wasm32"))]
pub fn publish_place(api: &CloudApi, origin: &CloudOrigin, dom: &mut WeakDom, roots: &[Ref],
    existing: bool, vt: VersionType, overwrite: bool, approved: bool,
    cancel: &std::sync::atomic::AtomicBool, progress: impl FnMut(String)) -> Result<(SaveOutcome, Vec<u8>, Remap), String> {
    let map = publish(api, origin, dom, roots, approved, cancel, progress)?;
    let bytes = place_bytes(dom, roots)?;
    if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset upload cancelled before place publication; confirmed assets retained for retry".into()); }
    let outcome = if existing {
        api.save_place(origin, &bytes, false, vt, overwrite).map_err(|e| e.0)?
    } else {
        SaveOutcome::Saved { version: api.upload_place(origin.universe_id, origin.place_id, &bytes, false, vt).map_err(|e| e.0)? }
    };
    Ok((outcome, bytes, map))
}

#[cfg(target_arch = "wasm32")]
pub async fn publish_place(api: &CloudApi, origin: &CloudOrigin, dom: &mut WeakDom, roots: &[Ref],
    existing: bool, vt: VersionType, overwrite: bool, approved: bool,
    cancel: &std::sync::atomic::AtomicBool, progress: impl FnMut(String)) -> Result<(SaveOutcome, Vec<u8>, Remap), String> {
    let map = publish(api, origin, dom, roots, approved, cancel, progress).await?;
    let bytes = place_bytes(dom, roots)?;
    if cancel.load(std::sync::atomic::Ordering::Acquire) { return Err("Asset upload cancelled before place publication; confirmed assets retained for retry".into()); }
    let outcome = if existing {
        api.save_place_async(origin, &bytes, false, vt, overwrite).await.map_err(|e| e.0)?
    } else {
        SaveOutcome::Saved { version: api.upload_place_async(origin.universe_id, origin.place_id, &bytes, false, vt).await.map_err(|e| e.0)? }
    };
    Ok((outcome, bytes, map))
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use crate::doc::Document;
    use rbx_dom_weak::InstanceBuilder;
    use std::sync::{Arc, Mutex, atomic::{AtomicBool, AtomicU64, Ordering}};
    use rustudio_account::{Cookie, Endpoints, Profile, Session};
    use rustudio_account::mock::{MockReply, MockServer};
    use image::ImageEncoder;

    struct Store(std::path::PathBuf);
    impl Store {
        fn new() -> Self {
            static SEQ: AtomicU64 = AtomicU64::new(0);
            let root = std::env::temp_dir().join(format!("rustudio-local-assets-{}-{}", std::process::id(), SEQ.fetch_add(1, Ordering::Relaxed)));
            TEST_STORE.with(|s| *s.borrow_mut() = Some(root.clone()));
            Self(root)
        }
    }
    impl Drop for Store {
        fn drop(&mut self) {
            TEST_STORE.with(|s| *s.borrow_mut() = None);
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
    fn png() -> Vec<u8> {
        let mut bytes = Vec::new();
        image::codecs::png::PngEncoder::new(&mut bytes).write_image(&[255, 0, 0, 255], 1, 1, image::ExtendedColorType::Rgba8).unwrap();
        bytes
    }
    fn fixture() -> (Document, String) {
        let bytes = png();
        let imported = crate::asset_import::import_local_bytes("logo.png", &bytes, None, crate::asset_import::TargetKind::BasePart).unwrap();
        let decal = imported.descendants().find(|i| i.class == "Decal").unwrap();
        let source = crate::doc::decal_texture_content(decal).unwrap().as_uri().unwrap().to_owned();
        let mut d = Document::new_place();
        let parent = d.default_parent();
        let part = d.insert(parent, InstanceBuilder::new("Part"));
        for (class, name) in [("Decal", "First"), ("Texture", "Second")] {
            d.insert(part, InstanceBuilder::new(class).with_name(name)
                .with_property("Texture", Variant::ContentId(ContentId::from(source.as_str())))
                .with_property("TextureContent", Variant::Content(Content::from_uri(source.as_str())))
                .with_property("Transparency", Variant::Float32(0.25)));
        }
        (d, source)
    }
    fn check_refs(dom: &WeakDom, expected: &str) {
        let mut count = 0;
        for inst in dom.descendants().filter(|i| matches!(i.name.as_str(), "First" | "Second")) {
            assert_eq!(crate::doc::decal_texture_content(inst).unwrap().as_uri(), Some(expected));
            assert_eq!(inst.properties.get(&ustr("Transparency")), Some(&Variant::Float32(0.25)));
            count += 1;
        }
        assert_eq!(count, 2);
    }
    fn raw(bytes: &[u8]) -> WeakDom {
        let dom = rbx_binary::Deserializer::new()
            .reflection_database(crate::doc::decal_wire_read_db())
            .deserialize(bytes)
            .expect("decode without Decal/Texture texture migrations");
        for inst in dom.descendants().filter(|i| matches!(i.class.as_str(), "Decal" | "Texture")) {
            assert!(inst.properties.contains_key(&ustr("TextureContent")));
            for alias in ["Texture", "ColorMap", "ColorMapContent"] {
                assert!(!inst.properties.contains_key(&ustr(alias)), "unexpected serialized alias {alias}");
            }
        }
        dom
    }
    #[test]
    fn local_decal_persistence_after_registry_eviction() {
        let store = Store::new();
        let (mut d, source) = fixture();
        let first = store.0.join("first.rbxl");
        let second = store.0.join("second.rbxl");
        d.save_to(&first).unwrap();
        crate::assets::unregister_generated(&source);
        let mut reopened = Document::open(&first).unwrap();
        assert_eq!(load_import(&source).unwrap(), png());
        assert_eq!(*crate::assets::generated(&source).unwrap(), png());
        check_refs(&reopened.dom, &source);
        reopened.save_to(&second).unwrap();
        check_refs(&Document::open(&second).unwrap().dom, &source);
        let saved = raw(&std::fs::read(second).unwrap());
        check_refs(&saved, &source);
        for inst in saved.descendants().filter(|i| matches!(i.name.as_str(), "First" | "Second")) {
            assert!(inst.properties.contains_key(&ustr("TextureContent")));
            for alias in ["Texture", "ColorMap", "ColorMapContent"] { assert!(!inst.properties.contains_key(&ustr(alias))); }
        }
        crate::assets::unregister_generated(&source);
    }
    #[test]
    fn local_decal_explicit_empty_does_not_revive_stale_alias() {
        let mut d = Document::new_place();
        let parent = d.default_parent();
        let part = d.insert(parent, InstanceBuilder::new("Part"));
        let r = d.insert(part, InstanceBuilder::new("Decal")
            .with_property("TextureContent", Variant::Content(Content::none()))
            .with_property("Texture", Variant::ContentId(ContentId::from("rbxassetid://999"))));
        let bin = raw(&d.encode(&[r], false).unwrap());
        let inst = bin.descendants().find(|i| i.class == "Decal").unwrap();
        assert_eq!(inst.properties.get(&ustr("TextureContent")), Some(&Variant::Content(Content::none())));
        assert!(!inst.properties.contains_key(&ustr("Texture")));
    }
    #[test]
    fn local_decal_publish_place_mock() {
        let _store = Store::new();
        let (mut d, source) = fixture();
        let base = Arc::new(Mutex::new(String::new()));
        let base_ref = base.clone();
        let image = png();
        let server = MockServer::start(Arc::new(move |r| {
            match (r.method.as_str(), r.path.as_str()) {
                ("POST", "/apis/assets/user-auth/v1/assets") => MockReply::json(202, r#"{"path":"operations/decal"}"#),
                ("GET", "/apis/assets/user-auth/v1/operations/decal") => MockReply::json(200, r#"{"done":true,"response":{"assetId":"555001","revisionId":"1"}}"#),
                ("GET", "/assetdelivery/v2/assetId/555001") | ("GET", "/assetdelivery/v2/assetId/555000") => {
                    let suffix = if r.path.ends_with("555001") { "wrapper" } else { "image" };
                    MockReply::json(200, &serde_json::json!({"locations":[{"location": format!("{}/cdn/{suffix}", base_ref.lock().unwrap())}]}).to_string()).with_header("roblox-assetversionnumber", "1")
                }
                ("GET", "/cdn/wrapper") => MockReply { status: 200, headers: vec![], body: b"<roblox version=\"4\"><Item class=\"Decal\"><Properties><Content name=\"Texture\"><url>rbxassetid://555000</url></Content></Properties></Item></roblox>".to_vec() },
                ("GET", "/cdn/image") => MockReply { status: 200, headers: vec![], body: image.clone() },
                ("PATCH", "/apis/asset-permissions-api/v1/assets/permissions") => MockReply::json(200, r#"{"successAssetIds":[555000,555001],"errors":[]}"#),
                ("GET", "/assetdelivery/v2/assetId/101") => MockReply::json(200, r#"{"locations":[{"location":"http://127.0.0.1:9/unused"}]}"#).with_header("roblox-assetversionnumber", "1"),
                ("PATCH", "/apis/assets/user-auth/v1/assets/101") => MockReply::json(202, r#"{"path":"operations/place"}"#),
                ("GET", "/apis/assets/user-auth/v1/operations/place") => MockReply::json(200, r#"{"done":true,"response":{"revisionId":"2","isPublished":true}}"#),
                _ => MockReply::json(404, "{}"),
            }
        })).unwrap();
        *base.lock().unwrap() = server.base.clone();
        let api = CloudApi::new(Session::unchecked(Cookie::new(".ROBLOSECURITY=mock-local-assets").unwrap(), Profile { id: 1, name: "mock".into(), display_name: "mock".into() }), Endpoints::mock(&server.base), None);
        let origin = CloudOrigin { universe_id: 102, place_id: 101, version: 1, name: "Test".into(), experience: "Test".into(), root_place_id: 101, creator_id: 1, creator_type: CreatorKind::User, creator_name: "mock".into(), team_create: None, local_copy: false };
        let cancel = AtomicBool::new(false);
        let (mut snapshot, roots) = d.save_snapshot();
        assert!(publish_place(&api, &origin, &mut snapshot, &roots, false, VersionType::Published, false, false, &cancel, |_| {}).is_err());
        assert!(server.requests().is_empty());
        let mut final_map = Remap::new();
        for existing in [false, true] {
            let (mut snapshot, roots) = d.save_snapshot();
            let (outcome, bytes, map) = publish_place(&api, &origin, &mut snapshot, &roots, existing, VersionType::Published, false, true, &cancel, |_| {}).unwrap();
            assert!(matches!(outcome, SaveOutcome::Saved { version: 2 }));
            assert_eq!(map.get(&source).map(String::as_str), Some("rbxassetid://555000"));
            let requests = server.requests();
            let sent = requests.iter().rev().find(|r| r.method == "PATCH" && r.path == "/apis/assets/user-auth/v1/assets/101").unwrap();
            let offset = sent.body.windows(bytes.len()).position(|w| w == bytes.as_slice()).unwrap();
            let payload = &sent.body[offset..offset + bytes.len()];
            check_refs(&raw(payload), "rbxassetid://555000");
            assert!(payload.windows(4).any(|w| w == [0x28, 0xb5, 0x2f, 0xfd]));
            assert_eq!(requests.iter().filter(|r| r.method == "POST" && r.path == "/apis/assets/user-auth/v1/assets").count(), 1);
            assert_eq!(requests.iter().filter(|r| r.method == "PATCH" && r.path == "/apis/asset-permissions-api/v1/assets/permissions").count(), 1);
            check_refs(&d.dom, &source);
            final_map = map;
        }
        remap_document(&mut d, &final_map);
        check_refs(&d.dom, "rbxassetid://555000");
        let saved = _store.0.join("published.rbxl");
        d.save_to(&saved).unwrap();
        check_refs(&Document::open(&saved).unwrap().dom, "rbxassetid://555000");
        crate::assets::unregister_generated(&source);
    }
}

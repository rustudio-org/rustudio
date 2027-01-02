//! `AssetService:CreatePlatformContentAsync`: publishes an object as a new
//! asset or as a new version of one, and answers with Content pinned to that
//! version. What it takes, checks and raises follows Roblox's reference for the
//! method (Creator Hub, Studio 0.751).
//!
//! Not here: assets for data that Studio derives from a tree (the geometry of
//! unions, texture packs of a SurfaceAppearance, layered clothing), which goes
//! along inside the tree as it does with CreateAssetAsync, and Studio's own
//! per-minute limit, whose size Roblox doesn't document.

use super::*;
use crate::runtime::editable::OPAQUE_PREFIX;
use rbx_dom_weak::types::{Content, ContentType};
use rbx_dom_weak::{InstanceBuilder, Ustr, WeakDom};
use rustudio_core::doc;

const DESCRIPTION: &str = "Created with CreatePlatformContentAsync";

/// The Structured Error the method raises: a table with `Code`, `Message` and
/// the field that belongs to the code.
#[derive(Debug)]
struct Refusal {
    code: &'static str,
    message: String,
    detail: Option<Detail>,
}

#[derive(Debug, PartialEq)]
enum Detail {
    Argument(String),
    Reason(&'static str),
    Retryable(bool),
}

impl Refusal {
    fn new(code: &'static str, message: impl Into<String>) -> Refusal {
        Refusal { code, message: message.into(), detail: None }
    }

    fn argument(name: &str, message: impl Into<String>) -> Refusal {
        Refusal { detail: Some(Detail::Argument(name.into())), ..Refusal::new("InvalidArgument", message) }
    }

    fn failed(message: impl Into<String>, retryable: bool) -> Refusal {
        Refusal { detail: Some(Detail::Retryable(retryable)), ..Refusal::new("UploadFailed", message) }
    }

    /// The code for an upload's error. ESTIMATE: Roblox documents the codes,
    /// not which answer of its servers gives which.
    fn upload(message: String) -> Refusal {
        let lower = message.to_ascii_lowercase();
        let has = |text: &str| lower.contains(text);
        if has("http 429") {
            Refusal::new("RateLimited", message)
        } else if has("http 413") {
            Refusal::new("TooLarge", message)
        } else if has("moderat") || has("http 400") || (has("upload operation failed") && has("invalid")) {
            Refusal::new("ContentRejected", message)
        } else if has("http 404") || classify_error(&message) == "PermissionDenied" {
            Refusal::new("PermissionDenied", message)
        } else {
            // (once Roblox has the file, a retry could make a second asset)
            let accepted = rustudio_account::cloud::is_unconfirmed(&message) || has("upload operation failed");
            Refusal::failed(message, !accepted)
        }
    }

    fn table(self, lua: &Lua) -> mlua::Result<Value> {
        let t = lua.create_table()?;
        t.set("Code", self.code)?;
        t.set("Message", self.message)?;
        match self.detail {
            Some(Detail::Argument(name)) => t.set("Argument", name)?,
            Some(Detail::Reason(reason)) => t.set("Reason", reason)?,
            Some(Detail::Retryable(retryable)) => t.set("Retryable", retryable)?,
            None => {}
        }
        Ok(Value::Table(t))
    }
}

/// What stops a call: its Structured Error, or a string error from before the
/// method runs (an argument of the wrong Luau type).
enum Stop {
    Refused(Refusal),
    Error(mlua::Error),
}

impl From<Refusal> for Stop {
    fn from(r: Refusal) -> Stop {
        Stop::Refused(r)
    }
}

impl From<mlua::Error> for Stop {
    fn from(e: mlua::Error) -> Stop {
        Stop::Error(e)
    }
}

// ------------------------------------------------------------------ options

#[derive(Default)]
struct Options {
    name: Option<String>,
    description: Option<String>,
    creator: Option<u64>,
    /// CreatorType: whether it is a group.
    group: Option<bool>,
    is_package: Option<bool>,
    target: Option<u64>,
}

impl Options {
    fn read(table: Option<&mlua::Table>) -> Result<Options, Stop> {
        let mut o = Options::default();
        let Some(table) = table else { return Ok(o) };
        for pair in table.pairs::<Value, Value>() {
            let (key, value) = pair?;
            let key = key.to_string()?;
            let expects = match (key.as_str(), &value) {
                ("Name", Value::String(s)) => {
                    o.name = Some(s.to_string_lossy());
                    continue;
                }
                ("Description", Value::String(s)) => {
                    o.description = Some(s.to_string_lossy());
                    continue;
                }
                ("IsPackage", Value::Boolean(b)) => {
                    o.is_package = Some(*b);
                    continue;
                }
                ("CreatorId", v) => {
                    o.creator = positive_u64(v);
                    if o.creator.is_some() {
                        continue;
                    }
                    "the ID of a user or group"
                }
                ("CreatorType", v) => match opt_ud::<LEnumItem>(v).filter(|e| e.enum_type == "AssetCreatorType") {
                    Some(e) => {
                        o.group = Some(e.name == "Group");
                        continue;
                    }
                    None => "an Enum.AssetCreatorType",
                },
                ("UpdateTarget", v) => {
                    o.target = target_id(v);
                    if o.target.is_some() {
                        continue;
                    }
                    "\"rbxassetid://\" and an asset ID, as a string or Content"
                }
                ("Name" | "Description", _) => "a string",
                ("IsPackage", _) => "a boolean",
                _ => return Err(Refusal::argument(&key, format!("unknown option '{key}'")).into()),
            };
            return Err(Refusal::argument(&key, format!("option '{key}' expects {expects}")).into());
        }
        Ok(o)
    }

    /// Refuses the options that don't go with this kind of upload.
    fn check(&self, asset_type: &str) -> Result<(), Refusal> {
        let given = [
            ("Name", self.name.is_some()),
            ("Description", self.description.is_some()),
            ("CreatorId", self.creator.is_some()),
            ("CreatorType", self.group.is_some()),
            ("IsPackage", self.is_package.is_some()),
        ];
        let first = |skip: usize| given.iter().skip(skip).find(|(_, given)| *given).map(|(key, _)| *key);
        if self.target.is_some() {
            if !matches!(asset_type, "Model" | "Plugin" | "Animation") {
                return Err(Refusal::argument("UpdateTarget", format!("{asset_type} assets can't get new versions yet")));
            }
            if let Some(key) = first(0) {
                return Err(Refusal::argument(key, format!("option '{key}' doesn't go with 'UpdateTarget': a new version keeps it")));
            }
        } else if let Some(key) = first(1).filter(|_| asset_type == "Audio") {
            return Err(Refusal::argument(key, format!("option '{key}' doesn't apply to Audio")));
        }
        if self.is_package.is_some() && asset_type != "Model" {
            return Err(Refusal::argument("IsPackage", format!("option 'IsPackage' doesn't apply to {asset_type}")));
        }
        if self.group == Some(true) && self.creator.is_none() {
            return Err(Refusal::argument("CreatorId", "a group needs its 'CreatorId'"));
        }
        Ok(())
    }
}

/// The asset an `UpdateTarget` names, whichever version it says.
fn target_id(v: &Value) -> Option<u64> {
    let content = crate::runtime::editable::content_of(v)?;
    let rest = content.as_uri()?.strip_prefix("rbxassetid://")?;
    let (id, tail) = rest.split_at(rest.find(|c: char| !c.is_ascii_digit()).unwrap_or(rest.len()));
    if !(tail.is_empty() || tail.starts_with(['&', '?'])) {
        return None;
    }
    id.parse().ok().filter(|id| *id > 0)
}

// ------------------------------------------------------------ nested content

/// An image or mesh inside a tree that isn't an asset yet: it is published
/// first, and the copy of the tree then refers to that asset.
struct Nested {
    asset_type: &'static str,
    payload: UploadPayload,
    /// Where it is used, as errors name it (`Crate.Body.MeshContent`).
    path: String,
}

/// The copy of an instance and its descendants that gets published.
struct Tree {
    dom: WeakDom,
    root: Ref,
    nested: Vec<Nested>,
    /// The properties that hold nested content: an index into `nested`, or
    /// None for what can't be published and is left empty.
    uses: Vec<(Ref, Ustr, Option<usize>)>,
}

#[derive(PartialEq, Eq, Hash)]
enum Source {
    Object(Ref),
    Opaque(String),
}

fn path_of(dom: &WeakDom, root: Ref, r: Ref, property: &str) -> String {
    let mut path = vec![property.to_string()];
    let mut at = Some(r);
    while let Some(inst) = at.and_then(|r| dom.get_by_ref(r)) {
        path.push(inst.name.clone());
        at = (inst.referent() != root).then(|| inst.parent());
    }
    path.reverse();
    path.join(".")
}

/// The file of an EditableImage or EditableMesh, or of a DataModel-scoped
/// (opaque) copy of one. Ok(None) is content that can't become an asset.
fn nested_file(dom: &WeakDom, source: &Source) -> Result<Option<(&'static str, UploadPayload)>, String> {
    Ok(Some(match source {
        Source::Object(r) => match dom.get_by_ref(*r).map(|i| i.class.as_str()) {
            Some("EditableImage") => ("Image", UploadPayload::ImagePng(crate::runtime::editable::image_rgba(*r)?)),
            Some("EditableMesh") => ("Mesh", UploadPayload::Bytes(crate::runtime::editable::serialize_mesh_bytes(*r)?)),
            class => return Err(format!("{} can't be published", class.unwrap_or("a destroyed object"))),
        },
        Source::Opaque(uri) => {
            let Some(bytes) = rustudio_core::assets::generated(uri) else { return Ok(None) };
            if uri.starts_with(rustudio_core::editable_source::OPAQUE_MESH_PREFIX) {
                ("Mesh", UploadPayload::Bytes((*bytes).clone()))
            } else if bytes.starts_with(b"\x89PNG") {
                ("Image", UploadPayload::Bytes((*bytes).clone()))
            } else {
                return Ok(None);
            }
        }
    }))
}

impl Tree {
    /// Copies the instance `r` with all that is in it, and the paths of the
    /// properties left empty.
    fn copy(from: &WeakDom, r: Ref) -> Result<(Tree, Vec<String>), Refusal> {
        let mut dom = WeakDom::new(InstanceBuilder::new("DataModel"));
        let (roots, copies) = from.clone_multiple_into_external_mapped(&[r], &mut dom);
        let mut tree = Tree { dom, root: roots[0], nested: Vec::new(), uses: Vec::new() };
        let mut known: HashMap<Source, Option<usize>> = HashMap::new();
        let (mut skipped, mut rejected) = (Vec::new(), Vec::new());
        let mut queue = std::collections::VecDeque::from([r]);
        while let Some(at) = queue.pop_front() {
            let Some(inst) = from.get_by_ref(at) else { continue };
            queue.extend(inst.children());
            let Some(&copy) = copies.get(&at) else { continue };
            for (key, value) in &inst.properties {
                let source = match value {
                    Variant::Content(c) => match c.value() {
                        ContentType::Object(o) => Source::Object(*o),
                        ContentType::Uri(uri) if uri.starts_with(OPAQUE_PREFIX) => Source::Opaque(uri.clone()),
                        _ => continue,
                    },
                    _ => continue,
                };
                let index = match known.get(&source) {
                    Some(index) => *index,
                    None => {
                        let index = match nested_file(from, &source) {
                            Ok(Some((asset_type, payload))) => {
                                Some(tree.nest(Nested { asset_type, payload, path: path_of(from, r, at, key) }))
                            }
                            Ok(None) => {
                                skipped.push(path_of(from, r, at, key));
                                None
                            }
                            Err(why) => {
                                rejected.push(format!("{}: {why}", path_of(from, r, at, key)));
                                None
                            }
                        };
                        known.insert(source, index);
                        index
                    }
                };
                tree.uses.push((copy, *key, index));
                // The same content under its older name (MeshId, Image, …).
                for (old, _) in inst.properties.iter().filter(|(_, v)| matches!(v, Variant::ContentId(_))) {
                    if doc::content_twin(old) == Some(key.as_str()) {
                        tree.uses.push((copy, *old, index));
                    }
                }
            }
        }
        if !rejected.is_empty() {
            return Err(Refusal::argument("object", format!("content that can't be published: {}", rejected.join("; "))));
        }
        Ok((tree, skipped))
    }

    /// The index of `new` among the nested content; images with the same
    /// pixels are one.
    fn nest(&mut self, new: Nested) -> usize {
        let same = self.nested.iter().position(|old| match (&old.payload, &new.payload) {
            (UploadPayload::ImagePng(a), UploadPayload::ImagePng(b)) => {
                (a.width, a.height) == (b.width, b.height) && a.pixels == b.pixels
            }
            _ => false,
        });
        same.unwrap_or_else(|| {
            self.nested.push(new);
            self.nested.len() - 1
        })
    }

    /// The tree's file, its nested content now at `uris`.
    fn encode(mut self, uris: &[String]) -> Result<Vec<u8>, String> {
        for (r, key, index) in &self.uses {
            let uri = index.map(|i| uris[i].clone()).unwrap_or_default();
            let Some(value) = self.dom.get_by_ref_mut(*r).and_then(|i| i.properties.get_mut(key)) else { continue };
            *value = match value {
                Variant::ContentId(_) => Variant::ContentId(uri.into()),
                _ if uri.is_empty() => Variant::Content(Content::none()),
                _ => Variant::Content(Content::from_uri(uri)),
            };
        }
        if rustudio_core::terrain_store::has_stand_in(&self.dom) {
            rustudio_core::terrain_store::materialize(&mut self.dom);
        }
        let mut out = Vec::new();
        doc::binary_to_writer(&mut out, &self.dom, &[self.root]).map_err(|e| e.to_string())?;
        Ok(out)
    }
}

// ------------------------------------------------------------------- the call

enum What {
    File(UploadPayload),
    Tree(Tree),
}

struct Job {
    spec: UploadSpec,
    what: What,
    /// A user named as the creator, who has to be the one signed in.
    user: Option<u64>,
    /// `spec.asset_type`'s number, for the type of an UpdateTarget.
    type_id: u64,
    /// The name and description of nested assets.
    nested: (String, String),
    session: rustudio_core::play_session::Session,
}

/// Checks a call and takes the copy that is published.
fn begin(lua: &Lua, object: &Value, asset_type: &Value, options: &Value) -> Result<Job, Stop> {
    let object = match object {
        Value::Nil => None,
        v => Some(opt_inst(v).ok_or_else(|| rt_err("Unable to cast value to Object"))?),
    };
    let asset_type = match asset_type {
        Value::Nil => return Err(rt_err("Argument 2 missing or nil").into()),
        v => crate::ltypes::enum_arg(Some(v), "AssetType", "Model").map_err(|_| rt_err("Unable to cast value to AssetType"))?,
    };
    let options = match options {
        Value::Nil => None,
        Value::Table(t) => Some(t),
        _ => return Err(rt_err("Unable to cast value to Dictionary").into()),
    };
    if world(lua)?.mode != RunMode::Edit {
        return Err(Refusal::new("UnsupportedContext", "CreatePlatformContentAsync can only be used in the Edit datamodel").into());
    }
    if let Err(no) = crate::runtime::domains::plugin_api::create_assets(lua) {
        return Err(Refusal { detail: Some(Detail::Reason(no.reason)), ..Refusal::new("NotAllowed", no.message) }.into());
    }
    let api_type = match asset_type.name.as_str() {
        "Model" => "Model",
        "Plugin" => "Plugin",
        "Animation" => "Animation",
        "Mesh" => "Mesh",
        "Image" => "Image",
        "Audio" => "Audio",
        other => return Err(Refusal::argument("assetType", format!("Enum.AssetType.{other} is not supported")).into()),
    };
    let o = Options::read(options)?;
    o.check(api_type)?;
    let r = object.ok_or_else(|| Refusal::argument("object", "there is no object to publish"))?;
    let w = world(lua)?;
    let session = w.session.clone();
    let dom = &w.d().dom;
    let inst = dom.get_by_ref(r).ok_or_else(|| Refusal::argument("object", "the object no longer exists"))?;
    let class = inst.class.to_string();
    let fits = match api_type {
        "Mesh" => class == "EditableMesh",
        "Image" => class == "EditableImage",
        "Audio" => class == "AudioTextToSpeech",
        "Animation" => doc::is_a(&class, "AnimationClip"),
        _ => doc::is_a(&class, "Instance"),
    };
    if !fits {
        return Err(Refusal::argument("object", format!("{class} can't be published as Enum.AssetType.{api_type}")).into());
    }
    // (EditableMesh and EditableImage have no Name of their own)
    let own_name = if matches!(api_type, "Mesh" | "Image") { String::new() } else { inst.name.clone() };
    let name = o.name.filter(|n| !n.is_empty()).unwrap_or(own_name);
    if name.is_empty() && o.target.is_none() {
        return Err(Refusal::argument("Name", "the asset needs a name: set the option 'Name'").into());
    }
    let description = o.description.unwrap_or_else(|| DESCRIPTION.into());
    let object_refused = |e: String| Refusal::argument("object", e);
    let (filename, mime, what) = match api_type {
        "Mesh" => {
            let bytes = crate::runtime::editable::serialize_mesh_bytes(r).map_err(object_refused)?;
            ("asset.mesh", "model/x-file-mesh-data", What::File(UploadPayload::Bytes(bytes)))
        }
        "Image" => {
            let rgba = crate::runtime::editable::image_rgba(r).map_err(object_refused)?;
            ("asset.png", "image/png", What::File(UploadPayload::ImagePng(rgba)))
        }
        "Audio" => {
            drop(w);
            let (speech, universe) = crate::runtime::domains::media::speech_request(lua, r)
                .map_err(|e| object_refused(crate::runtime::describe_error(&e)))?;
            ("asset.ogg", "audio/ogg", What::File(UploadPayload::Speech(speech, universe)))
        }
        _ => {
            let (tree, skipped) = Tree::copy(dom, r)?;
            drop(w);
            for path in skipped {
                let line = format!("CreatePlatformContentAsync: {path} can't be published, so it is empty in the asset");
                world(lua)?.output.push((rustudio_core::log::Level::Warn, line));
            }
            ("asset.rbxm", "model/x-rbxm", What::Tree(tree))
        }
    };
    let group = o.group == Some(true);
    let new = o.target.is_none();
    Ok(Job {
        spec: UploadSpec {
            asset_type: api_type,
            filename,
            mime,
            // (left out, a new version keeps the asset's)
            display_name: if new { name.clone() } else { String::new() },
            description: if new { description.clone() } else { String::new() },
            group_id: o.creator.filter(|_| group),
            asset_id: o.target,
            expected_price: None,
            is_package: o.is_package.unwrap_or(true),
        },
        what,
        user: o.creator.filter(|_| !group),
        type_id: asset_type.value as u64,
        nested: (name, description),
        session,
    })
}

/// Uploads a file and gives the URI of the version it made.
fn send(api: &CloudApi, spec: &UploadSpec, bytes: &[u8]) -> Result<String, Refusal> {
    let made = upload(api, spec, bytes).map_err(Refusal::upload)?;
    let version = match made.revision_id {
        Some(version) => version,
        None if spec.asset_id.is_none() => 1,
        None => {
            let message = "Roblox didn't say which version it made. It may have gone through: look at the asset's versions before trying again.";
            return Err(Refusal::failed(message, false));
        }
    };
    cache_uploaded_bytes(AssetRef { id: made.asset_id, version: Some(version) }, bytes);
    Ok(format!("rbxassetid://{}&version={version}", made.asset_id))
}

fn publish(job: Job) -> Result<String, Refusal> {
    let Job { mut spec, what, user, type_id, nested: (nested_name, nested_description), session } = job;
    let api = open_cloud_api().map_err(|(_, why)| Refusal::new("PermissionDenied", why))?;
    session.may_send().map_err(|why| Refusal::failed(why, true))?;
    let me = api.session.profile.id;
    if let Some(user) = user.filter(|user| *user != me) {
        return Err(Refusal::new("PermissionDenied", format!("this account can't create assets for user {user}")));
    }
    let mut group_id = spec.group_id;
    let mut someone_else = None;
    if let Some(target) = spec.asset_id {
        let asset = api.asset_owner(target).map_err(|e| Refusal::upload(e.0))?;
        if asset.type_id != type_id {
            return Err(Refusal::argument("UpdateTarget", format!("asset {target} isn't of type {}", spec.asset_type)));
        }
        if asset.group {
            group_id = Some(asset.creator_id);
        } else if asset.creator_id != me {
            someone_else = Some(asset.creator_id);
        }
    }
    let bytes = match what {
        What::File(payload) => payload.into_bytes(&mut spec, &session).map_err(|(_, why)| Refusal::upload(why))?,
        What::Tree(mut tree) => {
            let nested = std::mem::take(&mut tree.nested);
            if let (Some(user), false) = (someone_else, nested.is_empty()) {
                let why = format!("the asset belongs to user {user}, and this account can't create its images and meshes for them");
                return Err(Refusal::new("PermissionDenied", why));
            }
            let mut uris = Vec::with_capacity(nested.len());
            for Nested { asset_type, payload, path } in nested {
                let (filename, mime) = match asset_type {
                    "Mesh" => ("asset.mesh", "model/x-file-mesh-data"),
                    _ => ("asset.png", "image/png"),
                };
                let mut spec = UploadSpec {
                    asset_type,
                    filename,
                    mime,
                    display_name: if nested_name.is_empty() { asset_type.into() } else { nested_name.clone() },
                    description: nested_description.clone(),
                    group_id,
                    asset_id: None,
                    expected_price: None,
                    is_package: true,
                };
                let uri = payload
                    .into_bytes(&mut spec, &session)
                    .map_err(|(_, why)| Refusal::upload(why))
                    .and_then(|bytes| send(&api, &spec, &bytes))
                    .map_err(|mut no| {
                        no.message = format!("{path}: {}", no.message);
                        // (the root itself was never sent)
                        if let Some(Detail::Retryable(retryable)) = &mut no.detail {
                            *retryable = true;
                        }
                        no
                    })?;
                uris.push(uri);
            }
            tree.encode(&uris).map_err(|why| Refusal::argument("object", why))?
        }
    };
    send(&api, &spec, &bytes)
}

#[derive(Default)]
struct Jobs(HashMap<u64, Receiver<Result<String, Refusal>>>);

pub(super) fn install(lua: &Lua) -> mlua::Result<()> {
    lua.set_app_data(Jobs::default());
    // begin(object, assetType, options) -> token | nil, error
    let begin = lua.create_function(|lua, (object, asset_type, options): (Value, Value, Value)| {
        let job = match begin(lua, &object, &asset_type, &options) {
            Ok(job) => job,
            Err(Stop::Refused(no)) => return Ok((None, no.table(lua)?)),
            Err(Stop::Error(e)) => return Ok((None, Value::String(lua.create_string(crate::runtime::describe_error(&e))?))),
        };
        let token = NEXT.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = mpsc::channel();
        lua.app_data_mut::<Jobs>().unwrap().0.insert(token, rx);
        std::thread::spawn(move || {
            let _ = tx.send(publish(job));
        });
        Ok((Some(token), Value::Nil))
    })?;
    // poll(token) -> nil while it runs, else content | nil, error
    let poll = lua.create_function(|lua, token: u64| {
        let result = {
            let mut jobs = lua.app_data_mut::<Jobs>().unwrap();
            let result = match jobs.0.get(&token).map(Receiver::try_recv) {
                Some(Err(TryRecvError::Empty)) => return Ok((Value::Nil, Value::Nil)),
                Some(Ok(result)) => result,
                _ => Err(Refusal::failed("the upload stopped", false)),
            };
            jobs.0.remove(&token);
            result
        };
        Ok(match result {
            Ok(uri) => (crate::runtime::editable::content_value(lua, &Content::from_uri(uri))?, Value::Nil),
            Err(no) => (Value::Nil, no.table(lua)?),
        })
    })?;
    lua.load(
        r#"
local begin, poll = ...
__rs_lua_methods.CreatePlatformContentAsync = function(self, object, assetType, options)
    if typeof(self) ~= 'Instance' or not self:IsA('AssetService') then
        error('CreatePlatformContentAsync is not a valid member of ' .. tostring(self), 2)
    end
    local token, refused = begin(object, assetType, options)
    if not token then error(refused, 0) end
    while true do
        local content, refused = poll(token)
        if refused then error(refused, 0) end
        if content then return content end
        task.wait()
    end
end
"#,
    )
    .set_name("=rustudio.assets_cloud.platform")
    .call::<()>((begin, poll))
}

#[cfg(test)]
mod tests {
    use super::super::tests::{run_lua_script, MockCloudGuard};
    use super::*;
    use rustudio_account::mock::{MockReply, MockServer};

    const HELPERS: &str = r#"
local AS = game:GetService('AssetService')
local function refused(want, ...)
    local ok, err = pcall(AS.CreatePlatformContentAsync, AS, ...)
    assert(not ok and type(err) == 'table' and type(err.Message) == 'string', tostring(err))
    for key, value in want do assert(err[key] == value, `{key} is {err[key]}, not {value}: {err.Message}`) end
end
local function done(ok, err)
    print(if ok then 'all-fine' else 'failed: ' .. (if type(err) == 'table' then `{err.Code}: {err.Message}` else tostring(err)))
    __create_test_done()
end
"#;

    fn check(mode: RunMode, body: &str) {
        let output = run_lua_script(mode, &format!("{HELPERS}\ndone(pcall(function()\n{body}\nend))"));
        assert!(output.iter().any(|(_, line)| line.contains("all-fine")), "{output:?}");
    }

    /// The model in the body of an upload.
    fn model_of(body: &[u8]) -> WeakDom {
        let at = body.windows(8).position(|w| w == b"<roblox!").expect("a model");
        doc::Document::decode(&body[at..]).unwrap()
    }

    #[test]
    fn publishes_a_model_and_a_new_version_of_it() {
        let server = MockServer::start(Arc::new(|r| match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/economy/v2/assets/99000301/details") => {
                MockReply::json(200, r#"{"AssetTypeId":10,"Creator":{"CreatorType":"User","CreatorTargetId":42}}"#)
            }
            ("POST", "/apis/assets/user-auth/v1/assets") => {
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"99000301","revisionId":"1"}}"#)
            }
            ("PATCH", "/apis/assets/user-auth/v1/assets/99000301") => {
                MockReply::json(200, r#"{"done":true,"response":{"assetId":"99000301","revisionId":"2"}}"#)
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        let _guard = MockCloudGuard::set(Some(&server));
        check(
            RunMode::Edit,
            r#"
local model = Instance.new('Model')
model.Name = 'Tree'
Instance.new('Part', model)
local first = AS:CreatePlatformContentAsync(model, Enum.AssetType.Model, { IsPackage = false })
assert(typeof(first) == 'Content' and first.Uri == 'rbxassetid://99000301&version=1', tostring(first))
for _, target in { first, 'rbxassetid://99000301' } do
    local second = AS:CreatePlatformContentAsync(model, Enum.AssetType.Model, { UpdateTarget = target })
    assert(second.Uri == 'rbxassetid://99000301&version=2', tostring(second))
end
AS:CreatePlatformContentAsync(Instance.new('KeyframeSequence'), Enum.AssetType.Animation)
refused({ Code = 'InvalidArgument', Argument = 'UpdateTarget' }, model, Enum.AssetType.Plugin, { UpdateTarget = first })
refused({ Code = 'PermissionDenied' }, model, Enum.AssetType.Model, { UpdateTarget = 'rbxassetid://5' })
refused({ Code = 'PermissionDenied' }, model, Enum.AssetType.Model, { CreatorId = 43 })
"#,
        );
        let sent: Vec<_> = server.requests().into_iter().filter(|r| r.method != "GET").collect();
        assert_eq!(sent.iter().map(|r| r.method.as_str()).collect::<Vec<_>>(), ["POST", "PATCH", "PATCH", "POST"]);
        let text = |i: usize| String::from_utf8_lossy(&sent[i].body).into_owned();
        assert!(text(0).contains(r#""displayName":"Tree""#) && text(0).contains(DESCRIPTION) && text(0).contains("PublishAsPackage"));
        assert!(!text(1).contains("displayName") && !text(1).contains(r#""description""#), "a version keeps the asset's");
        assert_eq!(model_of(&sent[0].body).root().children().len(), 1);
    }

    /// Images and meshes in a tree become assets of their own first; the
    /// instances of the place keep theirs.
    #[test]
    fn nested_content_is_published_before_the_tree() {
        let next = AtomicU64::new(99000401);
        let server = MockServer::start(Arc::new(move |r| match r.method.as_str() {
            "POST" => {
                let id = next.fetch_add(1, Ordering::SeqCst);
                MockReply::json(200, &format!(r#"{{"done":true,"response":{{"assetId":"{id}","revisionId":"1"}}}}"#))
            }
            _ => MockReply::json(404, "{}"),
        }))
        .unwrap();
        let _guard = MockCloudGuard::set(Some(&server));
        check(
            RunMode::Edit,
            r#"
local function image(color)
    local image = AS:CreateEditableImage({ Size = Vector2.new(2, 2) })
    image:DrawRectangle(Vector2.zero, image.Size, color, 0, Enum.ImageCombineType.Overwrite)
    return Content.fromObject(image)
end
local folder = Instance.new('Folder')
folder.Name = 'Icons'
for i, color in { Color3.new(1, 0, 0), Color3.new(1, 0, 0), Color3.new(0, 1, 0) } do
    local label = Instance.new('ImageLabel')
    label.Name = 'L' .. i
    label.ImageContent = image(color)
    label.Parent = folder
end
local made = AS:CreatePlatformContentAsync(folder, Enum.AssetType.Model, { Name = 'Pack' })
assert(made.Uri == 'rbxassetid://99000403&version=1', made.Uri)
assert(folder.L1.ImageContent.SourceType == Enum.ContentSourceType.Object, 'the place changed')
"#,
        );
        let sent = server.requests();
        assert_eq!(sent.len(), 3, "two different images, then the tree");
        for image in &sent[..2] {
            let text = String::from_utf8_lossy(&image.body);
            assert!(text.contains(r#""assetType":"Image""#) && text.contains(r#""displayName":"Pack""#), "{text}");
        }
        let model = model_of(&sent[2].body);
        let folder = model.get_by_ref(model.root().children()[0]).unwrap();
        let images: Vec<String> = folder
            .children()
            .iter()
            .map(|r| match &model.get_by_ref(*r).unwrap().properties[&rbx_dom_weak::ustr("ImageContent")] {
                Variant::Content(c) => c.as_uri().unwrap_or_default().to_string(),
                other => panic!("{other:?}"),
            })
            .collect();
        let (red, green) = ("rbxassetid://99000401&version=1", "rbxassetid://99000402&version=1");
        assert_eq!(images, [red, red, green]);
    }

    #[test]
    fn refuses_what_it_cannot_publish_before_it_sends_anything() {
        let server = MockServer::start(Arc::new(|_| MockReply::json(500, "{}"))).unwrap();
        let _guard = MockCloudGuard::set(Some(&server));
        check(
            RunMode::Edit,
            r#"
local model, image, mesh = Instance.new('Model'), AS:CreateEditableImage({ Size = Vector2.one }), AS:CreateEditableMesh()
local T = Enum.AssetType
local function argument(name, ...) refused({ Code = 'InvalidArgument', Argument = name }, ...) end
argument('object', nil, T.Model)
argument('object', model, T.Image, { Name = 'x' })
argument('object', image, T.Model, { Name = 'x' })
argument('object', model, T.Animation)
argument('object', mesh, T.Mesh, { Name = 'no faces' })
argument('assetType', model, T.Hat)
argument('Name', image, T.Image)
argument('Nmae', model, T.Model, { Nmae = 'x' })
argument('Name', model, T.Model, { Name = 5 })
argument('CreatorId', model, T.Model, { CreatorType = Enum.AssetCreatorType.Group })
argument('IsPackage', image, T.Image, { Name = 'x', IsPackage = true })
argument('Description', model, T.Model, { UpdateTarget = 'rbxassetid://5', Description = 'x' })
argument('Description', Instance.new('AudioTextToSpeech'), T.Audio, { Description = 'x' })
argument('UpdateTarget', image, T.Image, { UpdateTarget = 'rbxassetid://5' })
for _, target in { 'rbxassetid://0', 'rbxasset://5', 'rbxassetid://5x', '5', Content.none, Content.fromObject(image), 5 } do
    argument('UpdateTarget', model, T.Model, { UpdateTarget = target })
end
-- An argument of the wrong Luau type never reaches the method.
for _, call in { { 5, T.Model }, { model, nil }, { model, T.Model, 'x' } } do
    local ok, err = pcall(AS.CreatePlatformContentAsync, AS, call[1], call[2], call[3])
    assert(not ok and type(err) == 'string', tostring(err))
end
"#,
        );
        assert!(server.requests().is_empty());
        check(RunMode::Run, "refused({ Code = 'UnsupportedContext' }, Instance.new('Model'), Enum.AssetType.Model)");
    }

    #[test]
    fn upload_errors_get_their_documented_codes() {
        let code = |message: &str| {
            let no = Refusal::upload(message.into());
            (no.code, no.detail)
        };
        assert_eq!(code("Asset upload: HTTP 429: too many requests"), ("RateLimited", None));
        assert_eq!(code("Asset upload: HTTP 413: the file is too large for Roblox"), ("TooLarge", None));
        assert_eq!(code("Asset upload: HTTP 403: this account isn't allowed to do that"), ("PermissionDenied", None));
        assert_eq!(code("Asset upload: Roblox's moderation refused it, so asset 5 can't be used."), ("ContentRejected", None));
        assert_eq!(code("No connection to Roblox"), ("UploadFailed", Some(Detail::Retryable(true))));
        let lost = "Asset upload: Roblox did not confirm it (HTTP 502). It may have gone through";
        assert_eq!(code(lost), ("UploadFailed", Some(Detail::Retryable(false))));
    }

    /// Luau that a program runs without permission to upload publishes nothing,
    /// neither by itself nor from a handler or callback it leaves behind.
    #[test]
    fn a_program_without_permission_publishes_nothing() {
        let server = MockServer::start(Arc::new(|_| MockReply::json(500, "{}"))).unwrap();
        let _guard = MockCloudGuard::set(Some(&server));
        let rt = Runtime::new().unwrap();
        rt.enter(World::new(doc::Document::new_place(), RunMode::Edit));
        rt.bind_globals().unwrap();
        let code = r#"
local AS, Type = game:GetService('AssetService'), Enum.AssetType.Model
local function try(from)
    local _, err = pcall(AS.CreatePlatformContentAsync, AS, Instance.new('Model'), Type)
    local _, old = pcall(AS.CreateAssetAsync, AS, Instance.new('Model'), Type)
    workspace:SetAttribute(from, `{err.Code} {err.Reason} {string.find(old, 'asset:write', 1, true) ~= nil}`)
end
task.spawn(try, 'Itself')
task.delay(0, try, 'Later')
local event, callback = Instance.new('BindableEvent'), Instance.new('BindableFunction')
event.Event:Connect(try)
event:Fire('Handler')
callback.OnInvoke = try
task.spawn(callback.Invoke, callback, 'Callback')
"#;
        use crate::runtime::security::{with_main_identity, PROGRAM};
        with_main_identity(&rt.lua, PROGRAM, || {
            let f = rt.lua.load(code).into_function().unwrap();
            rt.lua.create_thread(f).unwrap().resume::<()>(()).unwrap();
        });
        for _ in 0..30 {
            rt.step(1.0 / 60.0);
        }
        for from in ["Itself", "Later", "Handler", "Callback"] {
            let got: Option<String> = rt.lua.load(format!("return workspace:GetAttribute('{from}')")).eval().unwrap();
            assert_eq!(got.as_deref(), Some("NotAllowed Declined true"), "{from}");
        }
        rt.leave();
        assert!(server.requests().is_empty());
    }
}

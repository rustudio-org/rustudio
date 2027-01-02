//! What a cancelled Play start still does once the next session could run, in
//! a process of its own: this computer's microphone and the universe that
//! plays are process-wide, and other tests start and stop sessions in parallel.

use std::net::TcpListener;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::Duration;

use rbx_dom_weak::InstanceBuilder;
use rustudio_engine::microphone;
use rustudio_engine::runtime::domains::data::PLAY_UNIVERSE;
use rustudio_engine::runtime::{RunMode, Runtime};
use rustudio_player::game::{Game, GameHost};

rustudio_core::isolate_tests!();

/// Never taken: a universe nobody has, whose DataStores Play may use live.
const UNIVERSE: u64 = 9;
const PATIENCE: Duration = Duration::from_secs(60);

/// (the tests are about what the process has one of)
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

/// The worker of a start, held right before the place's scripts run.
struct Held {
    is_there: Receiver<()>,
    go_on: Sender<()>,
    /// What the scripts left in Workspace's attribute `Said`, once the worker
    /// has ended its session.
    said: Receiver<String>,
}

struct Host(Mutex<Option<Worker>>);

struct Worker {
    is_there: Sender<()>,
    go_on: Receiver<()>,
    said: Sender<String>,
}

impl GameHost for Host {
    fn play_worker_host(&self) -> Box<dyn GameHost + Send> {
        Box::new(self.0.lock().unwrap().take().expect("one worker"))
    }
}

impl GameHost for Worker {
    fn load_plugins(&mut self, _: &Runtime) {
        self.is_there.send(()).unwrap();
        self.go_on.recv().unwrap();
    }

    fn unload_plugins(&mut self, rt: &Runtime) {
        let said = rt.lua.load("return tostring(game:GetService('Workspace'):GetAttribute('Said'))").eval();
        self.said.send(said.unwrap()).unwrap();
    }
}

/// A start of Run in the background, of a place with this server script.
fn start(source: &str) -> (Game, Held) {
    let mut game = Game::new(None);
    game.keep_game_settings = false;
    let cloud = rustudio_account::CloudOrigin { place_id: 5, universe_id: UNIVERSE, ..Default::default() };
    game.doc.cloud = Some(cloud);
    let root = game.doc.dom.root_ref();
    let http = game.doc.find_child(root, "HttpService").unwrap_or_else(|| game.doc.dom.insert(root, InstanceBuilder::new("HttpService")));
    game.doc.dom.get_by_ref_mut(http).unwrap().properties.insert("HttpEnabled".into(), true.into());
    let scripts = game.doc.find_child(root, "ServerScriptService").unwrap();
    game.doc.dom.insert(scripts, InstanceBuilder::new("Script").with_property("Source", source));
    let (there, is_there) = channel();
    let (go_on, go) = channel();
    let (tell, said) = channel();
    let worker = Worker { is_there: there, go_on: go, said: tell };
    game.start_play_threaded_async(RunMode::Run, &mut Host(Mutex::new(Some(worker))), false, None);
    assert!(game.is_play_starting());
    (game, Held { is_there, go_on, said })
}

impl Held {
    /// Lets the worker go on, until it has ended all it does.
    fn finish(self) -> String {
        self.go_on.send(()).unwrap();
        let said = self.said.recv_timeout(PATIENCE).expect("the worker ends its session");
        assert!(self.said.recv_timeout(PATIENCE).is_err(), "the worker goes");
        said
    }
}

/// Cancelled when its scripts can no longer be kept from starting: they can't
/// send anything.
#[test]
fn a_worker_cancelled_as_its_scripts_start_sends_nothing() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    std::env::set_var("RUSTUDIO_SCRATCH_UNIVERSE", UNIVERSE.to_string());
    let web = TcpListener::bind("127.0.0.1:0").unwrap();
    web.set_nonblocking(true).unwrap();
    let (mut game, held) = start(&format!(
        r#"
        local said = {{}}
        local function try(what, f)
            said[what] = 'waits'
            local ok, err = pcall(f)
            said[what] = if ok then 'sent' else (string.find(err, 'the playtest is over', 1, true) and 'refused' or err)
        end
        task.spawn(try, 'web', function()
            game:GetService('HttpService'):RequestAsync({{ Url = 'http://127.0.0.1:{port}/', Method = 'POST', Body = 'x' }})
        end)
        task.spawn(try, 'data', function()
            game:GetService('DataStoreService'):GetDataStore('Coins'):SetAsync('me', 1)
        end)
        workspace:SetAttribute('Said', `web {{said.web}}, data {{said.data}}`)
        "#,
        port = web.local_addr().unwrap().port()
    ));
    held.is_there.recv_timeout(PATIENCE).expect("the worker gets there");
    game.cancel_play_start();
    assert_eq!(held.finish(), "web refused, data refused");
    assert!(web.accept().is_err(), "nobody connected");
}

/// The next session's client has the microphone still when the late worker is
/// done.
#[test]
fn a_late_worker_leaves_the_next_sessions_microphone_alone() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let (mut game, held) = start("");
    held.is_there.recv_timeout(PATIENCE).expect("the worker gets there");
    game.cancel_play_start();
    let next = microphone::shared().user();
    next.claim(1, false);
    assert_eq!(next.speaker(), Some(1));
    held.finish();
    assert_eq!(next.speaker(), Some(1));
    next.claim(2, false);
    assert_eq!(next.speaker(), Some(2));
}

/// Which universe's DataStores a session has is said as it starts, never by a
/// worker, which may be late.
#[test]
fn a_late_worker_leaves_the_next_sessions_universe_alone() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    PLAY_UNIVERSE.store(0, Ordering::SeqCst);
    let (mut game, held) = start("");
    assert_eq!(PLAY_UNIVERSE.load(Ordering::SeqCst), UNIVERSE);
    const NEXT: u64 = 77;
    PLAY_UNIVERSE.store(NEXT, Ordering::SeqCst);
    held.is_there.recv_timeout(PATIENCE).expect("the worker gets there");
    game.cancel_play_start();
    held.finish();
    assert_eq!(PLAY_UNIVERSE.load(Ordering::SeqCst), NEXT);
}

//! Play-testing teleports, end to end, in a process of their own: the
//! pending request, the arrival's join data and the in-flight flag are
//! process-wide (one Play session in the editor), and the crate's other tests
//! start and stop Play sessions in parallel, which clear them. In the unit
//! test binary that made this test wait out its whole timeout now and then
//! (macOS and Windows CI).

use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use rbx_dom_weak::InstanceBuilder;
use rustudio_core::doc::Document;
use rustudio_core::play_session::Session;
use rustudio_engine::play_teleport::{self, Arrival, Request};
use rustudio_engine::runtime::{RunMode, Runtime, Side};
use rustudio_player::game::{Game, GameHost};
use rustudio_player::play_teleport::Teleport;

rustudio_core::isolate_tests!();

/// (one Play session in the process)
static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());

fn origin(place_id: u64, universe_id: u64) -> rustudio_account::CloudOrigin {
    rustudio_account::CloudOrigin { place_id, universe_id, ..Default::default() }
}

/// A server TeleportAsync to the open place ends the session and starts
/// another on the edit document (unsaved edits included), whose player
/// arrives with the data; Stop then brings the edit document back.
#[test]
fn teleport_to_the_open_place_restarts_play_with_join_data() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    let mut game = Game::new(None);
    game.doc.cloud = Some(origin(5, 9));
    let edit_id = game.doc.id;
    game.start_play_joined();
    assert!(game.is_playing());
    assert_eq!(game.run_luau(Side::Server, r#"
        assert(game.PlaceId==5 and game.GameId==9)
        local p=game:GetService('Players'):GetPlayers()[1]
        assert(next(p:GetJoinData())==nil)
        workspace:SetAttribute('session',1)
        local o=Instance.new('TeleportOptions');o:SetTeleportData({coins=3})
        assert(game:GetService('TeleportService'):TeleportAsync(5,{p},o)==nil)
    "#), None);
    let ctx = egui::Context::default();
    let t = Instant::now();
    let mut ready = false;
    // (generous: a cold CI runner without Studio content is slow to build
    // the destination session)
    while !ready && t.elapsed() < Duration::from_secs(60) {
        game.play_tick(&ctx, 1.0 / 60.0, &mut (), true, false);
        ready = game.poll_teleport();
    }
    assert!(ready, "the destination never got ready");
    game.stop_play(&mut ());
    assert_eq!(game.doc.id, edit_id, "Stop of the old session brings the edit document back");
    game.start_play_joined();
    assert_eq!(game.run_luau(Side::Server, r#"
        assert(game.PlaceId==5 and game.GameId==9)
        assert(workspace:GetAttribute('session')==nil,'a fresh server from the edit document')
        local j=game:GetService('Players'):GetPlayers()[1]:GetJoinData()
        assert(j.SourcePlaceId==5 and j.SourceGameId==9 and j.TeleportData.coins==3 and j.Members==nil)
    "#), None);
    assert_eq!(game.run_luau(Side::Client, r#"
        local d=game:GetService('TeleportService'):GetLocalPlayerTeleportData()
        assert(d and d.coins==3)
    "#), None);
    game.stop_play(&mut ());
    assert_eq!(game.doc.id, edit_id);
    // A plain Play afterwards is no teleport's arrival.
    game.start_play_joined();
    assert_eq!(game.run_luau(Side::Server, r#"
        assert(next(game:GetService('Players'):GetPlayers()[1]:GetJoinData())==nil)
    "#), None);
    game.stop_play(&mut ());
}

/// Tells of the session each DataModel is part of, before its scripts run.
struct Host(Sender<(Side, Session)>);

impl GameHost for Host {
    fn play_worker_host(&self) -> Box<dyn GameHost + Send> {
        Box::new(Host(self.0.clone()))
    }

    fn load_plugins(&mut self, rt: &Runtime) {
        let w = rt.world_mut().unwrap();
        let _ = self.0.send((w.side, w.session.clone()));
    }
}

/// A place whose server and clients say in the Output that they run.
fn place(place_id: u64) -> Document {
    let mut game = Game::new(None);
    let mut doc = std::mem::replace(&mut game.doc, Document::placeholder());
    doc.cloud = Some(origin(place_id, 9));
    let root = doc.dom.root_ref();
    for (service, class, side) in [("ServerScriptService", "Script", "server"), ("ReplicatedFirst", "LocalScript", "client")] {
        let parent = doc.find_child(root, service).unwrap();
        let source = format!("print('{side} of', game.PlaceId)");
        doc.dom.insert(parent, InstanceBuilder::new(class).with_property("Source", source));
    }
    doc
}

/// Play on its threads, as the editor and the player app run it.
struct Threaded {
    game: Game,
    host: Host,
    models: Receiver<(Side, Session)>,
    /// The Output's lines before the latest start.
    seen: usize,
    in_background: bool,
}

impl Threaded {
    fn new(doc: Document, in_background: bool) -> Self {
        let (tx, models) = channel();
        let mut game = Game::new(None);
        game.default_player_scripts = false;
        game.keep_game_settings = false;
        game.doc = doc;
        Self { game, host: Host(tx), models, seen: 0, in_background }
    }

    fn start(&mut self, clients: Option<usize>) {
        self.seen = self.game.log.len();
        let (game, host) = (&mut self.game, &mut self.host);
        match (clients, self.in_background) {
            (None, false) => game.start_play_threaded(RunMode::Play, host, false, None),
            (None, true) => game.start_play_threaded_async(RunMode::Play, host, false, None),
            (Some(n), false) => game.start_play_multi_threaded(n, host, false, None),
            (Some(n), true) => game.start_play_multi_threaded_async(n, host, false, None, false),
        }
    }

    fn until(&mut self, what: &str, mut is_done: impl FnMut(&mut Game) -> bool) {
        let ctx = egui::Context::default();
        let end = Instant::now() + Duration::from_secs(60);
        while !is_done(&mut self.game) {
            let log = || self.game.log.iter().map(|l| &l.text).collect::<Vec<_>>();
            assert!(Instant::now() < end, "{what}: {:?}", log());
            if !self.game.poll_play_start(&mut self.host) {
                self.game.play_tick(&ctx, 1.0 / 60.0, &mut self.host, true, false);
                self.game.drain_play_clients_for_render(None);
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The session that just started: the scripts of `place_id` run on the
    /// server and on `clients` clients, all in one session that may speak and
    /// send.
    fn runs(&mut self, place_id: u64, clients: usize) -> Session {
        let seen = self.seen;
        self.until(&format!("the scripts of {place_id} run"), |game| {
            let count = |side: &str| {
                let line = format!("{side} of {place_id}");
                game.log[seen..].iter().filter(|l| l.text.contains(&line)).count()
            };
            (count("server"), count("client")) == (1, clients)
        });
        let models: Vec<_> = self.models.try_iter().collect();
        assert_eq!(models.iter().filter(|(side, _)| *side == Side::Server).count(), 1);
        assert_eq!(models.len(), 1 + clients);
        let session = models[0].1.clone();
        assert!(models.iter().all(|(_, s)| s.is_same(&session)));
        assert!(session.may_speak().is_ok() && session.may_send().is_ok());
        session
    }

    /// What the editor does once the destination is ready.
    fn arrive(&mut self, old: &Session) {
        self.game.stop_play(&mut self.host);
        assert!(old.may_speak().is_err(), "the session it left is over");
        self.start(None);
    }

    fn ask(&self, place_id: u64) {
        assert!(play_teleport::request(Request {
            place_id,
            universe_id: 9,
            source_place_id: 7,
            source_universe_id: 9,
            data_json: None,
            reserved: false,
            user_ids: Vec::new(),
        }));
    }
}

/// Every teleport, there and back, and every restart is a session of its own,
/// whose scripts run and may speak; one that fails leaves the session as is.
#[test]
fn every_teleport_and_restart_on_threads_is_a_session_of_its_own() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    for in_background in [false, true] {
        let mut play = Threaded::new(place(5), in_background);
        play.start(None);
        let first = play.runs(5, 1);
        assert!(play.game.has_play_worker());

        // (signed out: the place can't be loaded)
        play.ask(8);
        play.until("the teleport fails", |game| {
            assert!(!game.poll_teleport());
            game.log.iter().any(|l| l.text.starts_with("Teleport to place 8 failed"))
        });
        assert!(play.game.is_playing() && first.may_speak().is_ok() && first.may_send().is_ok());

        // A server script's, to the open place.
        assert_eq!(play.game.run_luau(Side::Server, r#"
            local Players = game:GetService('Players')
            game:GetService('TeleportService'):TeleportAsync(5, { Players:GetPlayers()[1] })
        "#), None);
        play.until("the open place is ready", |game| game.poll_teleport());
        play.arrive(&first);
        let second = play.runs(5, 1);

        // To another place, as when its download is done, and back.
        let arrival = Arrival { source_place_id: 5, source_universe_id: 9, data_json: None, members: None };
        play.game.teleport_to = Some(Teleport { doc: place(7), place_id: 7, universe_id: 9, arrival });
        play.arrive(&second);
        let there = play.runs(7, 1);
        play.ask(5);
        play.until("the way back is ready", |game| game.poll_teleport());
        play.arrive(&there);
        let back = play.runs(5, 1);

        play.game.stop_play(&mut play.host);
        play.start(None);
        let again = play.runs(5, 1);
        play.game.stop_play(&mut play.host);

        let all = [first, second, there, back, again];
        for (i, a) in all.iter().enumerate() {
            assert!(all[..i].iter().all(|b| !a.is_same(b)));
            assert!(a.may_speak().is_err() && a.may_send().is_ok(), "stopped, not cancelled");
        }
    }
}

/// Server & Clients: its test players don't teleport, as in Studio. The call
/// fails for a group; for one alone its client says so. Everyone stays, in
/// the same session, which goes on; and starting again is a new one.
#[test]
fn test_players_stay_in_server_and_clients() {
    let _alone = ONE_AT_A_TIME.lock().unwrap_or_else(|e| e.into_inner());
    const NO_CONTEXT: &str = "Cannot Teleport in the current Studio context.";
    for (clients, in_background) in [(1, false), (2, false), (2, true)] {
        let mut play = Threaded::new(place(5), in_background);
        play.start(Some(clients));
        let session = play.runs(5, clients);
        for idx in 0..clients {
            assert_eq!(play.game.run_luau_client(idx, r#"
                local me = game:GetService('Players').LocalPlayer
                me.OnTeleport:Connect(function(state, place) print('state', me.Name, state.Name, place) end)
                game:GetService('TeleportService').TeleportInitFailed:Connect(function(player, result, why, place, options)
                    print('failed', me.Name, player.Name, result.Name, why, place, options:GetTeleportData().coins)
                end)
            "#), None);
        }
        let teleport = |who: &str| {
            format!(
                "local options = Instance.new('TeleportOptions') options:SetTeleportData({{ coins = 3 }})
                game:GetService('TeleportService'):TeleportAsync(5, {who}, options)"
            )
        };
        if clients > 1 {
            let err = play.game.run_luau(Side::Server, &teleport("game:GetService('Players'):GetPlayers()"));
            let guest = "TeleportPartyAsync error: Doesn't support a guest.";
            assert!(err.as_deref().is_some_and(|e| e.contains(guest)), "{err:?}");
        }
        assert_eq!(play.game.run_luau(Side::Server, &teleport("{ game:GetService('Players').Player1 }")), None);
        let lines = [
            "state Player1 Failed 5".to_string(),
            format!("raiseTeleportInitFailedEvent: Teleport failed because {NO_CONTEXT} (Failure)"),
            format!("failed Player1 Player1 Failure {NO_CONTEXT} 5 3"),
        ];
        play.until("Player1's client hears that it failed", |game| {
            assert!(!game.poll_teleport());
            lines.iter().all(|line| game.log.iter().any(|l| l.text.contains(line)))
        });
        // Nobody else's does, nobody left, and the scripts go on.
        assert!(!play.game.log.iter().any(|l| l.text.contains("failed Player2") || l.text.contains("state Player2")));
        let everyone = format!("assert(#game:GetService('Players'):GetPlayers() == {clients}) workspace:SetAttribute('On', true)");
        assert_eq!(play.game.run_luau(Side::Server, &everyone), None);
        play.until("the session goes on", |game| {
            (0..clients).all(|idx| game.run_luau_client(idx, "assert(workspace:GetAttribute('On'))").is_none())
        });
        assert!(play.game.is_playing() && !play_teleport::in_flight());
        assert!(session.may_speak().is_ok() && session.may_send().is_ok());

        play.game.stop_play(&mut play.host);
        play.start(Some(clients));
        assert!(!play.runs(5, clients).is_same(&session));
        play.game.stop_play(&mut play.host);
    }
}

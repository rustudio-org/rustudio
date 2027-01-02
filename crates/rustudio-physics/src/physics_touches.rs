//! Which parts touch, and what scripts hear of it. rapier and the solver report
//! collider pairs; Touched and TouchEnded are about parts, and a part keeps its
//! touches when its colliders are made anew (a Size or Material change, a
//! rebuilt world). The rules are as observed in Studio 0.751.0.7511605 (Play,
//! server and client):
//!
//! - A pair that overlaps from the start, or that a script creates, parents,
//!   unanchors or moves into an overlap, fires Touched in the next step. One of the
//!   two must be loose and awake: an anchored part moved onto a sleeping one fires
//!   nothing, but TouchEnded still follows when they part.
//! - Anchoring, unparenting or destroying a part ends its touches.
//! - A change of CanCollide, CollisionGroup, Shape or CanQuery and a weld made
//!   start them anew: TouchEnded, then Touched. (A weld broken does here too; that
//!   wasn't measured.) So does the first handler on a part that touched already: two
//!   parts that collide, or whose other one is heard. Size, Material, Massless, RootPriority and CustomPhysicalProperties
//!   leave them alone.
//! - The end of a touch wakes what is loose in it.
//! - With CanTouch off nothing fires, not even the TouchEnded of a touch that
//!   Touched reported; switched on again, the touch counts as new.
use super::*;

type Pair = (Ref, Ref);
type Colliders = (rp::ColliderHandle, rp::ColliderHandle);

#[derive(Default)]
struct Touch {
    /// Collider pairs in contact now, and one of them.
    colliders: u32,
    at: Option<Colliders>,
    /// CanTouch lets the pair fire: its end fires TouchEnded.
    counts: bool,
    /// Its colliders were removed: it goes on if their successors touch too.
    renewed: bool,
    /// Began or ended since the last report.
    fresh: bool,
}

#[derive(Default)]
pub(super) struct Touches {
    open: HashMap<Colliders, Pair>,
    /// Those of them reported to begin once more: two parts that stop colliding by
    /// their groups overlap before the solver lets go of their contact. The end that
    /// follows starts the touch anew.
    again: HashSet<Colliders>,
    pairs: HashMap<Pair, Touch>,
    renewed: Vec<Pair>,
    fresh: Vec<Pair>,
    /// Parts changed since the last report: what starts their touches anew, and a
    /// CanTouch write.
    pub(super) restarted: HashSet<Ref>,
    pub(super) can_touch: HashSet<Ref>,
}

impl Touches {
    fn key(&self, a: Ref, b: Ref) -> Pair {
        if self.pairs.contains_key(&(b, a)) { (b, a) } else { (a, b) }
    }

    /// The world is made anew: its first contacts are the old touches going on.
    pub(super) fn new_world(&mut self) {
        self.open.clear();
        self.again.clear();
        self.renewed.clear();
        for (&pair, t) in &mut self.pairs {
            t.colliders = 0;
            t.renewed = true;
            self.renewed.push(pair);
        }
    }

    /// `senses`: the colliders overlap without colliding.
    fn began(&mut self, at: Colliders, a: Ref, b: Ref, can_touch: bool, senses: bool) -> Option<Pair> {
        let pair = self.key(a, b);
        if self.open.insert(at, pair).is_some() {
            if senses {
                self.again.insert(at);
            }
            return None;
        }
        let t = self.pairs.entry(pair).or_default();
        t.at = Some(at);
        t.colliders += 1;
        if t.colliders > 1 || std::mem::take(&mut t.renewed) {
            return None;
        }
        t.counts = can_touch;
        t.fresh = true;
        self.fresh.push(pair);
        can_touch.then_some(pair)
    }

    /// `removed`: one of the colliders is gone.
    fn ended(&mut self, at: Colliders, removed: bool) -> Option<Pair> {
        let pair = self.open.remove(&at)?;
        let t = self.pairs.get_mut(&pair)?;
        t.colliders -= 1;
        if t.colliders > 0 {
            if t.at == Some(at) {
                t.at = None;
            }
            return None;
        }
        if removed {
            t.renewed = true;
            self.renewed.push(pair);
            return None;
        }
        self.pairs.remove(&pair).filter(|t| t.counts).map(|_| pair)
    }
}

impl Physics {
    /// Whether a contact can start a touch: something loose in it is awake.
    fn contact_awake(&self, at: Colliders) -> bool {
        [at.0, at.1].into_iter().any(|c| {
            self.world.colliders.get(c).and_then(|c| c.parent()).and_then(|b| self.world.bodies.get(b))
                .is_some_and(|b| !b.is_fixed() && !b.is_sleeping())
        })
    }

    /// The touches that began and ended (`true`: began) since the last report, in
    /// order, without those of parts nothing hears.
    pub(super) fn report_touches(&mut self, doc: &Document) -> Vec<(Ref, Ref, bool)> {
        let events = std::mem::take(&mut *self.collector.0.lock().unwrap_or_else(|e| e.into_inner()));
        let mut touches = std::mem::take(&mut self.touches);
        let can_touch = |r: Ref| !matches!(doc.prop(r, "CanTouch"), Some(Variant::Bool(false)));
        let mut out = Vec::new();
        // A touch that ends and begins at once starts anew, whether awake or not.
        let mut ended: HashSet<Pair> = HashSet::default();
        let has_proxies = !self.link.proxy_colliders.is_empty();
        let is_player = |h: rp::ColliderHandle| {
            self.link.player.is_some()
                && self.world.colliders.get(h).and_then(|c| c.parent()) == self.link.player
        };
        for (c1, c2, started) in events {
            let at = if c1.into_raw_parts() <= c2.into_raw_parts() { (c1, c2) } else { (c2, c1) };
            if !started {
                let removed = [c1, c2].into_iter().any(|c| self.world.colliders.get(c).is_none());
                let again = touches.again.remove(&at) && !removed;
                let pair = touches.open.get(&at).copied().filter(|_| again);
                if let Some((a, b)) = touches.ended(at, removed) {
                    out.push((a, b, false));
                    ended.insert((a, b));
                }
                if let Some((a, b)) = pair {
                    out.extend(touches.began(at, a, b, can_touch(a) && can_touch(b), true).map(|(a, b)| (a, b, true)));
                }
                continue;
            }
            if has_proxies {
                let pa = self.link.proxy_colliders.contains(&c1);
                let pb = self.link.proxy_colliders.contains(&c2);
                if (pa || pb) && ((pa && pb) || !(if pa { is_player(c2) } else { is_player(c1) })) {
                    continue;
                }
            }
            let (Some(&a), Some(&b)) = (self.by_collider.get(&c1), self.by_collider.get(&c2)) else { continue };
            let senses = self.world.colliders.get(c1).zip(self.world.colliders.get(c2)).is_some_and(|(x, y)| x.only_senses(y));
            if let Some((a, b)) = touches.began(at, a, b, can_touch(a) && can_touch(b), senses) {
                if self.contact_awake(at) || ended.contains(&(a, b)) || ended.contains(&(b, a)) {
                    out.push((a, b, true));
                }
            }
        }
        // Colliders removed without a successor that touches.
        for pair in std::mem::take(&mut touches.renewed) {
            if touches.pairs.get(&pair).is_some_and(|t| t.renewed) && touches.pairs.remove(&pair).is_some_and(|t| t.counts) {
                out.push((pair.0, pair.1, false));
            }
        }
        let (restarted, written) = (std::mem::take(&mut touches.restarted), std::mem::take(&mut touches.can_touch));
        if !(restarted.is_empty() && written.is_empty()) {
            for (&(a, b), t) in touches.pairs.iter_mut().filter(|(_, t)| !t.fresh) {
                let of = |set: &HashSet<Ref>| set.contains(&a) || set.contains(&b);
                if of(&written) {
                    let counts = can_touch(a) && can_touch(b);
                    if std::mem::replace(&mut t.counts, counts) != counts {
                        if counts && t.at.is_none_or(|at| self.contact_awake(at)) {
                            out.push((a, b, true));
                        }
                        continue;
                    }
                }
                if t.counts && of(&restarted) {
                    out.extend([(a, b, false), (a, b, true)]);
                }
            }
        }
        for pair in touches.fresh.drain(..) {
            if let Some(t) = touches.pairs.get_mut(&pair) {
                t.fresh = false;
            }
        }
        self.touches = touches;
        for &(a, b, _) in out.iter().filter(|t| !t.2) {
            self.wake_part(a);
            self.wake_part(b);
        }
        if let Some(parts) = &self.touch_parts {
            out.retain(|(a, b, _)| parts.contains(a) || parts.contains(b));
        }
        out
    }

    /// Wakes what touches a part whose touches start anew: a sleeping body's
    /// contacts aren't looked at.
    pub(super) fn wake_restarted(&mut self) {
        if self.touches.restarted.is_empty() || self.touches.pairs.is_empty() {
            return;
        }
        let restarted = &self.touches.restarted;
        let pairs: Vec<Pair> = self.touches.pairs.keys().copied()
            .filter(|(a, b)| restarted.contains(a) || restarted.contains(b))
            .collect();
        for (a, b) in pairs {
            self.wake_part(a);
            self.wake_part(b);
        }
    }

    /// Wakes the touching parts that collide only now, or no longer, after their
    /// groups changed (`old`: what they were).
    pub(super) fn wake_regrouped(&mut self, old: &HashMap<Ref, rp::InteractionGroups>) {
        if old.is_empty() {
            return;
        }
        let now = |r: Ref| self.parts.get(&r).and_then(|p| self.world.colliders.get(p.collider)).map(|c| c.collision_groups());
        let pairs: Vec<Pair> = self.touches.pairs.keys().copied()
            .filter(|(a, b)| old.contains_key(a) || old.contains_key(b))
            .filter(|&(a, b)| {
                let (Some(na), Some(nb)) = (now(a), now(b)) else { return false };
                let was = |r: Ref, n| old.get(&r).copied().unwrap_or(n);
                was(a, na).test(was(b, nb)) != na.test(nb)
            })
            .collect();
        for (a, b) in pairs {
            self.wake_part(a);
            self.wake_part(b);
        }
    }

    /// The touches of `parts` that count, for a side of the game that only now
    /// listens: (a, b, awake).
    pub fn touches_of(&self, parts: &rustc_hash::FxHashSet<Ref>) -> Vec<(Ref, Ref, bool)> {
        self.touches.pairs.iter()
            .filter(|((a, b), t)| t.counts && t.colliders > 0 && (parts.contains(a) || parts.contains(b)))
            .map(|(&(a, b), t)| (a, b, t.at.is_none_or(|at| self.contact_awake(at))))
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rbx_dom_weak::types::Vector3;
    use rbx_dom_weak::InstanceBuilder;

    const LOOSE: bool = false;
    const ANCHORED: bool = true;

    /// Block B at the origin and block A 2 studs into its top, without gravity: they
    /// only push each other when both collide. Each is (Anchored, CanCollide).
    struct Scene {
        doc: Document,
        a: Ref,
        b: Ref,
        p: Physics,
    }

    impl Scene {
        fn new(a: (bool, bool), b: (bool, bool)) -> Self {
            Self::apart(a, b, 2.)
        }

        fn apart(a: (bool, bool), b: (bool, bool), up: f32) -> Self {
            let mut doc = Document::new_place();
            let ws = doc.workspace().unwrap();
            doc.set_prop_live(ws, ustr("Gravity"), Variant::Float32(0.));
            let mut part = |(anchored, solid): (bool, bool), y| doc.dom.insert(ws, InstanceBuilder::new("Part")
                .with_property("Anchored", anchored)
                .with_property("CanCollide", solid)
                .with_property("Size", Vector3::new(4., 4., 4.))
                .with_property("CFrame", Self::at(y)));
            let (b, a) = (part(b, 200.), part(a, 200. + up));
            let p = Physics::new(&mut doc);
            Scene { doc, a, b, p }
        }

        fn at(y: f32) -> Variant {
            Variant::CFrame(Xform { pos: Vec3::Y * y, rot: Mat3::IDENTITY }.to_cframe())
        }

        fn set(&mut self, r: Ref, name: &str, v: impl Into<Variant>) {
            self.doc.set_prop_live(r, ustr(name), v.into());
        }

        /// One frame: "+" for Touched and "-" for TouchEnded of the pair, in order.
        fn frame(&mut self) -> String {
            self.p.sync(&mut self.doc);
            let (a, b) = (self.a, self.b);
            self.p.step(&mut self.doc, 1. / 60.).touches.into_iter()
                .filter(|&(x, y, _)| (x, y) == (a, b) || (x, y) == (b, a))
                .map(|(.., began)| if began { '+' } else { '-' })
                .collect()
        }

        fn frames(&mut self, n: usize) -> String {
            (0..n).map(|_| self.frame()).collect()
        }

        fn sleep(&mut self) {
            self.frames(200);
            for r in [self.a, self.b] {
                let body = self.p.body_of(r).and_then(|b| self.p.world.bodies.get(b));
                assert!(body.is_none_or(|b| b.is_sleeping()), "still awake");
            }
        }
    }

    #[test]
    fn overlap_from_the_start_touches_once() {
        for a in [(LOOSE, false), (LOOSE, true)] {
            for b in [(LOOSE, false), (LOOSE, true), (ANCHORED, false), (ANCHORED, true)] {
                let mut s = Scene::new(a, b);
                assert_eq!(s.frame(), "+", "{a:?} in {b:?}");
                if !(a.1 && b.1) {
                    assert_eq!(s.frames(30), "", "{a:?} in {b:?}: again");
                }
            }
        }
    }

    #[test]
    fn anchored_parts_and_one_assembly_never_touch() {
        for (a, b) in [(true, true), (false, true), (false, false)] {
            assert_eq!(Scene::new((ANCHORED, a), (ANCHORED, b)).frames(5), "");
        }
        let mut s = Scene::new((LOOSE, false), (LOOSE, true));
        s.doc.dom.insert(s.a, InstanceBuilder::new("WeldConstraint").with_property("Part0", s.a).with_property("Part1", s.b));
        s.p = Physics::new(&mut s.doc);
        assert_eq!(s.frames(5), "");
    }

    #[test]
    fn a_rebuilt_world_goes_on_with_its_touches() {
        for a in [(LOOSE, false), (LOOSE, true)] {
            let mut s = Scene::new(a, (ANCHORED, !a.1));
            assert_eq!(s.frame(), "+");
            s.p.reconcile(&s.doc);
            assert_eq!(s.frames(5), "", "touched twice");
            // Parted while the world is rebuilt: the touch still ends.
            s.set(s.a, "CFrame", Scene::at(300.));
            s.p.reconcile(&s.doc);
            assert_eq!(s.frames(5), "-");
        }
        // Resting solids too: their contact is found by another path.
        let mut s = Scene::apart((LOOSE, true), (ANCHORED, true), 3.99);
        assert_eq!(s.frame(), "+");
        s.p.reconcile(&s.doc);
        assert!(!s.frame().contains('+'), "touched twice");
    }

    #[test]
    fn anchoring_unparenting_and_destroying_end_a_touch() {
        type Change = fn(&mut Scene);
        let changes: [(&str, Change); 3] = [
            ("anchored", |s| s.set(s.a, "Anchored", true)),
            ("unparented", |s| { let out = s.doc.dom.root_ref(); s.doc.reparent(&[s.b], out); }),
            ("destroyed", |s| { s.doc.dom.destroy(s.b); s.doc.mark_tree(s.b); }),
        ];
        for (what, change) in changes {
            let mut s = Scene::new((LOOSE, false), (ANCHORED, true));
            assert_eq!(s.frame(), "+");
            change(&mut s);
            assert_eq!(s.frames(3), "-", "{what}");
        }
        let mut s = Scene::new((ANCHORED, false), (ANCHORED, true));
        assert_eq!(s.frame(), "");
        s.set(s.a, "Anchored", false);
        assert_eq!(s.frames(3), "+", "unanchored");
    }

    #[test]
    fn some_property_writes_start_a_touch_anew() {
        let writes: [(&str, Variant, &str); 7] = [
            ("CanCollide", true.into(), "-+"),
            ("CollisionGroup", "Other".to_string().into(), "-+"),
            ("Shape", rbx_dom_weak::types::Enum::from_u32(0).into(), "-+"),
            ("CanQuery", false.into(), "-+"),
            ("Size", Vector3::new(4.1, 4.1, 4.1).into(), ""),
            ("Material", rbx_dom_weak::types::Enum::from_u32(512).into(), ""),
            ("Massless", true.into(), ""),
        ];
        for on_loose in [true, false] {
            for (name, value, want) in writes.clone() {
                let mut s = Scene::new((LOOSE, false), (ANCHORED, false));
                assert_eq!(s.frame(), "+");
                let r = if on_loose { s.a } else { s.b };
                s.set(r, name, value);
                assert_eq!(s.frames(3), want, "{name}, on the loose part: {on_loose}");
            }
        }
        let mut s = Scene::new((LOOSE, false), (ANCHORED, false));
        let ws = s.doc.workspace().unwrap();
        let third = s.doc.dom.insert(ws, InstanceBuilder::new("Part").with_property("CFrame", Scene::at(230.)));
        s.doc.mark_tree(third);
        assert_eq!(s.frame(), "+");
        let weld = s.doc.dom.insert(third, InstanceBuilder::new("WeldConstraint").with_property("Part0", s.a).with_property("Part1", third));
        s.doc.mark_tree(weld);
        assert_eq!(s.frames(3), "-+", "welded to a third part");
    }

    #[test]
    fn can_touch_switches_a_touch_on_and_off() {
        for asleep in [false, true] {
            let mut s = Scene::new((LOOSE, false), (ANCHORED, true));
            s.set(s.a, "CanTouch", false);
            assert_eq!(s.frames(3), "");
            if asleep {
                s.sleep();
            }
            s.set(s.a, "CanTouch", true);
            assert_eq!(s.frames(3), "+", "asleep: {asleep}");
            s.set(s.a, "CanTouch", false);
            assert_eq!(s.frames(3), "");
            s.set(s.a, "CFrame", Scene::at(300.));
            assert_eq!(s.frames(3), "", "the end of a touch that no longer counts");
        }
        // The anchored part's switch doesn't wake the other one.
        let mut s = Scene::new((ANCHORED, true), (LOOSE, false));
        s.set(s.a, "CanTouch", false);
        s.sleep();
        s.set(s.a, "CanTouch", true);
        assert_eq!(s.frames(3), "");
    }

    #[test]
    fn an_anchored_part_moved_onto_a_sleeping_one_only_ends_a_touch() {
        for (asleep, moved_in) in [(true, ""), (false, "+")] {
            let mut s = Scene::apart((ANCHORED, false), (LOOSE, false), 12.);
            if asleep {
                s.sleep();
            }
            s.set(s.a, "CFrame", Scene::at(202.));
            assert_eq!(s.frames(3), moved_in, "asleep: {asleep}");
            s.set(s.a, "CFrame", Scene::at(212.));
            assert_eq!(s.frames(3), "-", "asleep: {asleep}");
            // Their parting woke the loose one.
            s.set(s.a, "CFrame", Scene::at(202.));
            assert_eq!(s.frames(3), "+", "asleep: {asleep}");
        }
    }

    #[test]
    fn a_first_handler_starts_an_awake_touch() {
        let hear = |s: &mut Scene, parts: &[Ref]| {
            s.p.note_heard(parts.iter().copied());
            s.p.set_touch_interest(parts.iter().copied().collect());
        };
        // Nobody hears either part: no overlap test, so the first handler begins it.
        for (asleep, want) in [(false, "+"), (true, "")] {
            let mut s = Scene::new((LOOSE, false), (ANCHORED, true));
            hear(&mut s, &[]);
            assert_eq!(s.frames(3), "");
            if asleep {
                s.sleep();
            }
            let a = s.a;
            hear(&mut s, &[a]);
            assert_eq!(s.frames(3), want, "asleep: {asleep}");
        }
        // One part is heard already: the other's first handler starts it anew. Its
        // handler going again changes nothing for the first one.
        for asleep in [false, true] {
            let mut s = Scene::new((LOOSE, false), (ANCHORED, true));
            let (a, b) = (s.a, s.b);
            hear(&mut s, &[a]);
            assert_eq!(s.frames(3), "+");
            if asleep {
                s.sleep();
            }
            s.p.note_heard([b]);
            s.p.set_touch_interest([a, b].into_iter().collect());
            assert_eq!(s.frames(3), "-+", "asleep: {asleep}");
            if asleep {
                s.sleep();
            }
            s.p.set_touch_interest([a].into_iter().collect());
            assert_eq!(s.frames(3), "", "asleep: {asleep}");
        }
    }

    /// Faces that only meet are no overlap, for a part that doesn't collide too.
    #[test]
    fn flush_faces_do_not_touch() {
        for solid in [false, true] {
            assert_eq!(Scene::apart((LOOSE, solid), (ANCHORED, true), 4.).frames(5), "", "solid: {solid}");
        }
        assert_eq!(Scene::apart((LOOSE, false), (ANCHORED, true), 3.99).frames(5), "+");
    }

    /// Collision groups that don't collide only keep the parts from pushing each
    /// other. Letting them collide, or not any more, starts the touch anew.
    #[test]
    fn parts_kept_apart_by_their_groups_touch() {
        for a_solid in [true, false] {
            let mut s = Scene::new((LOOSE, a_solid), (ANCHORED, true));
            {
                let mut groups = s.p.groups.lock().unwrap();
                groups.register("One").unwrap();
                groups.register("Two").unwrap();
                groups.set_collidable("One", "Two", false);
            }
            let (a, b) = (s.a, s.b);
            s.set(a, "CollisionGroup", "One".to_string());
            s.set(b, "CollisionGroup", "Two".to_string());
            assert_eq!(s.frames(30), "+", "solid: {a_solid}");
            let y = |s: &Scene| match s.doc.prop(s.a, "CFrame") {
                Some(Variant::CFrame(c)) => c.position.y,
                _ => f32::NAN,
            };
            assert!((y(&s) - 202.).abs() < 0.01, "pushed to {}", y(&s));
            if a_solid {
                s.p.groups.lock().unwrap().set_collidable("One", "Two", true);
                assert_eq!(s.frame(), "-+");
                s.frames(3);
                assert!(y(&s) > 202.05, "not pushed: {}", y(&s));
                // Apart again while the loose one sleeps on the other, and back.
                s.set(a, "CFrame", Scene::at(203.95));
                s.sleep();
                s.p.groups.lock().unwrap().set_collidable("One", "Two", false);
                assert_eq!(s.frames(3), "-+", "apart, asleep");
                s.set(a, "CFrame", Scene::at(202.));
                s.sleep();
                s.p.groups.lock().unwrap().set_collidable("One", "Two", true);
                assert_eq!(s.frame(), "-+", "colliding, asleep");
                s.frames(3);
                assert!(y(&s) > 202.05, "not pushed out of its sleep: {}", y(&s));
            }
            s.set(a, "CFrame", Scene::at(300.));
            assert!(s.frames(3).ends_with('-'));
        }
    }

    /// A fast part that ends a step deep inside a wall touches it once, and leaves it.
    #[test]
    fn a_fast_part_touches_a_wall_once_and_leaves_it() {
        let mut s = Scene::apart((LOOSE, true), (ANCHORED, true), 60.);
        s.set(s.b, "Size", Vector3::new(40., 20., 40.));
        let a = s.a;
        s.frame();
        s.p.set_velocity(a, Vec3::new(0., -900., 0.));
        let hit = s.frames(20);
        assert!(hit.starts_with('+') && !hit.contains("++"), "{hit}");
        s.set(a, "CFrame", Scene::at(400.));
        let all = hit + &s.frames(5);
        assert_eq!(all, "+-");
    }

    /// Parts that can't collide and that nobody hears cost no overlap test.
    #[test]
    fn unheard_groups_apart_make_no_pair() {
        let mut s = Scene::new((LOOSE, true), (ANCHORED, true));
        {
            let mut groups = s.p.groups.lock().unwrap();
            groups.register("One").unwrap();
            groups.set_collidable("One", "One", false);
        }
        let (a, b) = (s.a, s.b);
        for r in [a, b] {
            s.set(r, "CollisionGroup", "One".to_string());
        }
        s.p.set_touch_interest(Default::default());
        assert_eq!(s.frames(3), "");
        let (ca, cb) = (s.p.parts[&a].collider, s.p.parts[&b].collider);
        let pairs = &s.p.world.narrow_phase;
        assert!(pairs.contact_pair(ca, cb).is_none());
        assert_ne!(pairs.intersection_pair(ca, cb), Some(true));
        s.p.note_heard([a]);
        s.p.set_touch_interest([a].into_iter().collect());
        assert_eq!(s.frames(3), "+");
    }

    /// CanCollide on an anchored part wakes the sleeping one inside it: it is
    /// pushed out, and heard.
    #[test]
    fn turning_solid_wakes_what_is_inside() {
        let mut s = Scene::new((LOOSE, true), (ANCHORED, false));
        s.sleep();
        s.set(s.b, "CanCollide", true);
        assert_eq!(s.frame(), "-+");
    }
}

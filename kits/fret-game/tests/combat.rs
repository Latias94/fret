use std::num::NonZeroU64;

use fret_core::NavDirection;
use fret_game::{
    combat::{
        Aura, AuraStrip, BossPhaseBar, DamageNumberEvent, DamageNumberMotion, DamageNumberPool,
        DamageNumberProjection, FeedLane, KillFeed, LootTicker, WorldInteractCandidate,
        WorldInteractPrompt, WorldInteractStage,
    },
    stack::InputRoutePolicy,
};

#[test]
fn boss_projects_stacked_hp_and_only_the_current_layers_phase_notches() {
    let mut boss = BossPhaseBar::new(NonZeroU64::new(100).unwrap(), [280, 200, 125, 125, 0], 1.0);
    for (hp, stack_count, fill) in [
        (300, 3, 1.0),
        (225, 3, 0.25),
        (200, 2, 1.0),
        (175, 2, 0.75),
        (100, 1, 1.0),
        (0, 0, 0.0),
    ] {
        boss.set_hp(hp);
        let projection = boss.project();
        assert_eq!(
            (projection.stack_count, projection.fill),
            (stack_count, fill)
        );
    }
    assert!(boss.project().phase_notches.is_empty());

    boss.set_hp(200);
    boss.set_stagger(0.75);
    let projection = boss.project();
    assert_eq!(projection.stagger, 0.75);
    let notches = projection
        .phase_notches
        .iter()
        .map(|notch| (notch.remaining_hp, notch.position))
        .collect::<Vec<_>>();
    assert_eq!(notches, [(125, 0.25), (200, 1.0)]);

    let mut boss = BossPhaseBar::new(NonZeroU64::MIN, [], 1.0);
    boss.set_hp(u64::MAX);
    assert_eq!(boss.project().stack_count, u64::MAX);
    assert_eq!(boss.project().fill, 1.0);
}

#[test]
fn boss_combo_refreshes_on_hits_and_resets_at_the_inactivity_deadline() {
    let mut boss = BossPhaseBar::new(NonZeroU64::MIN, [], 1.0);
    boss.record_damage(10);
    boss.tick(0.75);
    boss.record_damage(15);
    boss.tick(0.75);
    assert_eq!(boss.project().combo_damage, 25);

    boss.record_damage(0);
    boss.tick(f32::NAN);
    assert_eq!(boss.project().combo_damage, 25);
    boss.tick(0.25);
    assert_eq!(boss.project().combo_damage, 0);
    boss.record_damage(3);
    assert_eq!(boss.project().combo_damage, 3);
}

#[test]
fn auras_keep_ties_ordered_by_key_and_admit_overflow_after_expiry() {
    let mut strip = AuraStrip::new(2, 0.5);
    for (key, priority, remaining) in [(3, 5, None), (2, 5, None), (1, 10, Some(1.0))] {
        strip.upsert(Aura {
            key,
            priority,
            remaining,
        });
    }
    assert!(strip.visible().map(|entry| entry.aura.key).eq([1, 2]));
    assert_eq!(strip.overflow_count(), 1);
    assert!(!strip.visible().next().unwrap().data_expiring);

    strip.tick(0.5);
    assert!(strip.visible().next().unwrap().data_expiring);
    strip.tick(0.5);
    assert!(strip.visible().map(|entry| entry.aura.key).eq([2, 3]));
    assert!(strip.visible().all(|entry| !entry.data_expiring));
    assert_eq!(strip.overflow_count(), 0);

    strip.upsert(Aura {
        key: 3,
        priority: 6,
        remaining: Some(0.25),
    });
    assert!(strip.visible().map(|entry| entry.aura.key).eq([3, 2]));
    assert!(strip.visible().next().unwrap().data_expiring);
}

#[test]
fn interact_prompt_routes_list_navigation_and_preserves_the_selected_target() {
    let candidate = |key, in_range| WorldInteractCandidate { key, in_range };
    let mut prompt = WorldInteractPrompt::new();
    assert!(prompt.project().is_none());

    prompt.set_candidates([candidate(1, false)]);
    assert_eq!(
        prompt.project(),
        Some(WorldInteractStage::Proximity { target: &1 })
    );
    assert_eq!(prompt.input_route_policy(), InputRoutePolicy::GAME_ONLY);
    assert_eq!(prompt.interaction_target(), None);

    prompt.set_candidates([candidate(1, true), candidate(1, true), candidate(2, false)]);
    assert_eq!(
        prompt.project(),
        Some(WorldInteractStage::InRange { target: &1 })
    );
    assert_eq!(prompt.input_route_policy(), InputRoutePolicy::GAME_ONLY);
    assert!(!prompt.scroll(1));
    assert!(!prompt.navigate(NavDirection::Down));

    prompt.set_candidates([candidate(1, true), candidate(2, true), candidate(3, true)]);
    assert_eq!(prompt.input_route_policy(), InputRoutePolicy::GAME_AND_UI);
    assert_eq!(
        prompt.input_route_policy().camera_look,
        InputRoutePolicy::GAME_ONLY.camera_look
    );
    assert_eq!(
        prompt.project(),
        Some(WorldInteractStage::DisambiguationList {
            candidates: &[1, 2, 3],
            selected: 0,
        })
    );
    assert!(prompt.navigate(NavDirection::Up));
    assert_eq!(prompt.interaction_target(), Some(&3));
    assert!(prompt.navigate(NavDirection::Down));
    assert_eq!(prompt.interaction_target(), Some(&1));
    assert!(prompt.scroll(-2));
    assert_eq!(prompt.interaction_target(), Some(&2));
    prompt.set_candidates([candidate(2, true), candidate(3, true), candidate(1, false)]);
    assert_eq!(prompt.interaction_target(), Some(&2));
    assert!(!prompt.navigate(NavDirection::Right));

    prompt.set_candidates([candidate(2, false), candidate(3, true)]);
    assert_eq!(prompt.interaction_target(), Some(&3));
    assert_eq!(prompt.input_route_policy(), InputRoutePolicy::GAME_ONLY);
    prompt.set_candidates([]);
    assert!(prompt.project().is_none());
}

#[test]
fn loot_coalesces_in_place_and_regular_overflow_preserves_the_rare_lane() {
    let regular = FeedLane::Regular;
    let rare = FeedLane::HighRarity;
    let mut loot = LootTicker::new(2, 1);
    assert!(loot.record(regular, "ore", "Ore", 2, 1.0));
    assert!(loot.record(regular, "herb", "Herb", 1, 1.0));
    assert!(loot.record(rare, "gem", "Gem", 1, 2.0));
    loot.tick(0.5);
    assert!(loot.record(regular, "ore", "Iron ore", 3, 1.0));
    {
        let mut entries = loot.entries(regular);
        let ore = entries.next().unwrap();
        assert_eq!(
            (ore.key, ore.payload, ore.count, ore.remaining),
            ("ore", "Iron ore", 5, 1.0)
        );
        assert_eq!(entries.next().unwrap().key, "herb");
        assert!(entries.next().is_none());
    }

    assert!(loot.record(regular, "coal", "Coal", 1, 0.25));
    assert!(
        loot.entries(regular)
            .map(|entry| entry.key)
            .eq(["herb", "coal"])
    );
    assert_eq!(loot.entries(rare).next().unwrap().key, "gem");
    loot.tick(0.5);
    assert_eq!(loot.entries(regular).len(), 0);
    assert_eq!(loot.entries(rare).len(), 1);
    assert!(loot.record(rare, "star", "Star", 1, 0.25));
    assert!(loot.entries(rare).map(|entry| entry.key).eq(["star"]));
    loot.tick(0.25);
    assert_eq!(loot.entries(rare).len(), 0);
}

#[test]
fn kill_feed_coalesces_host_payloads_with_saturating_counts() {
    let lane = FeedLane::Regular;
    let mut feed = KillFeed::new(1, 0);
    assert!(feed.record(lane, 7, (1, 2), u32::MAX, 1.0));
    assert!(feed.record(lane, 7, (1, 3), 1, 1.0));
    assert!(!feed.record(lane, 7, (1, 4), 1, 0.0));
    assert!(!feed.record(FeedLane::HighRarity, 9, (1, 5), 1, 1.0));
    let entry = feed.entries(lane).next().unwrap();
    assert_eq!((entry.count, entry.payload), (u32::MAX, (1, 3)));
    feed.tick(1.0);
    assert_eq!(feed.entries(lane).len(), 0);
}

#[test]
fn damage_numbers_project_paint_motion_and_reuse_the_same_slots_after_expiry() {
    let mut pool = DamageNumberPool::new(2);
    let event = DamageNumberEvent {
        amount: 42.0,
        critical: true,
    };
    let motion = DamageNumberMotion {
        duration: 1.0,
        drift: [12.0, -24.0],
        arc_height: 8.0,
    };
    assert_eq!(pool.capacity(), 2);
    assert!(pool.project(0).is_none());
    assert!(pool.project(2).is_none());
    assert_eq!(pool.spawn(event, motion), Some(0));
    assert_eq!(
        pool.project(0),
        Some(DamageNumberProjection {
            event,
            offset: [0.0, 0.0],
            alpha: 1.0,
        })
    );
    let second = DamageNumberEvent {
        amount: 17.0,
        critical: false,
    };
    assert_eq!(
        pool.spawn(
            second,
            DamageNumberMotion {
                duration: 2.0,
                ..motion
            }
        ),
        Some(1)
    );
    assert_eq!(pool.spawn(event, motion), None);

    pool.tick(0.5);
    assert_eq!(
        pool.project(0),
        Some(DamageNumberProjection {
            event,
            offset: [6.0, -20.0],
            alpha: 0.5,
        })
    );
    pool.tick(-1.0);
    assert_eq!(pool.project(0).unwrap().alpha, 0.5);
    pool.tick(0.5);
    assert!(pool.project(0).is_none());
    assert_eq!(pool.project(1).unwrap().event, second);
    assert_eq!(
        pool.spawn(
            event,
            DamageNumberMotion {
                duration: f32::NAN,
                ..motion
            }
        ),
        None
    );
    assert_eq!(pool.spawn(event, motion), Some(0));
    assert_eq!(pool.project(1).unwrap().alpha, 0.5);
    pool.tick(1.0);
    assert!(pool.project(0).is_none());
    assert!(pool.project(1).is_none());
}

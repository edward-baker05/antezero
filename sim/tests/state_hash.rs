//! `Game::state_hash`: equal states hash alike (clones, canonically equal
//! states reached by different paths), different states do not, and equal
//! hashes mean equal futures.

use std::collections::HashMap;

use sim::canon::{self, Canon};
use sim::card::Sticker;
use sim::data::{Back, BlindKind, Edition, HandType, Rank, Suit, TagKind};
use sim::game::HandSort;
use sim::rng::Xorshift;
use sim::{Action, AnyCard, Game, Phase, Stake};

const GAMES: u64 = 200;
const STEP_CAP: usize = 400;
const SEED_MIX: u64 = 2_654_435_761;

/// The decks the games cycle through (every one but the challenge deck).
const BACKS: [Back; 15] = [
	Back::Red,
	Back::Blue,
	Back::Yellow,
	Back::Green,
	Back::Black,
	Back::Magic,
	Back::Nebula,
	Back::Ghost,
	Back::Abandoned,
	Back::Checkered,
	Back::Zodiac,
	Back::Painted,
	Back::Anaglyph,
	Back::Plasma,
	Back::Erratic,
];

fn new_game(i: u64) -> Game {
	let (back, stake) = if i.is_multiple_of(25) {
		(Back::Black, Stake::Gold)
	} else {
		let n = usize::try_from(i).expect("small");
		(
			BACKS[n % BACKS.len()],
			Stake::ALL[(n / 3) % Stake::ALL.len()],
		)
	};
	Game::new_run(&format!("H{i}"), back, stake)
}

/// The next action: mostly the best-scoring play in a round, so games get
/// past the first blinds, and otherwise any legal action.
fn choose(g: &Game, x: &mut Xorshift, buf: &mut Vec<Action>) -> Action {
	g.legal_actions(buf);
	if g.flow.phase == Phase::Round && x.below(100) < 85 {
		let best = buf
			.iter()
			.filter_map(|&a| match a {
				Action::Play(mask) => {
					let score = g.clone().preview_play(mask).ok()?;
					Some((score, a))
				}
				_ => None,
			})
			.max_by(|a, b| a.0.total_cmp(&b.0));
		if let Some((_, a)) = best {
			return a;
		}
	}
	buf[x.below(buf.len())]
}

/// Plays `GAMES` games, calling `visit` on every state (the start and after
/// each step) with the random source, so a visit may branch off.
fn walk(mut visit: impl FnMut(&mut Game, &mut Xorshift, bool)) {
	let mut buf = Vec::new();
	for i in 0..GAMES {
		let mut g = new_game(i);
		let mut x = Xorshift::new((i + 1).wrapping_mul(SEED_MIX));
		visit(&mut g, &mut x, true);
		for _ in 0..STEP_CAP {
			if g.is_terminal() {
				break;
			}
			let a = choose(&g, &mut x, &mut buf);
			g.step(a).expect("a legal action steps");
			visit(&mut g, &mut x, false);
		}
	}
}

#[test]
fn clone_has_equal_hash() {
	walk(|g, _, _| assert_eq!(g.clone().state_hash(), g.state_hash()));
}

/// The hash and the canon of `g` as a search would see them: derived joker
/// values refreshed first (see the `hash` module docs), on a copy so that the
/// walk goes on with the game it had.
fn hashed(g: &Game) -> (u64, Canon) {
	let mut c = g.clone();
	let canon = canon::from_sim(&mut c);
	(c.state_hash(), canon)
}

#[test]
fn different_canon_never_shares_hash() {
	let mut seen: HashMap<u64, Canon> = HashMap::new();
	let mut distinct = 0usize;
	walk(|g, _, _| {
		let (h, c) = hashed(g);
		if let Some(old) = seen.get(&h) {
			assert_eq!(old, &c, "two canons share hash {h:#x}");
		} else {
			seen.insert(h, c);
			distinct += 1;
		}
	});
	assert!(distinct > 1_000, "too few states: {distinct}");
}

#[test]
fn hash_changes_with_every_canon_change() {
	let mut prev: Option<(u64, Canon)> = None;
	let mut changes = 0usize;
	walk(|g, _, first| {
		let now = hashed(g);
		if let Some((ph, pc)) = prev.as_ref().filter(|_| !first)
			&& *pc != now.1
		{
			assert_ne!(*ph, now.0, "the canon changed but the hash did not");
			changes += 1;
		}
		prev = Some(now);
	});
	assert!(changes > 1_000, "too few changes: {changes}");
}

/// Whether `a` and `b` stay in step: the same hash, the same terminality
/// and the same legal actions after every one of `steps` random actions.
fn same_future(a: &Game, b: &Game, x: &mut Xorshift, steps: usize) -> Result<(), String> {
	let (mut a, mut b) = (a.clone(), b.clone());
	let (mut la, mut lb) = (Vec::new(), Vec::new());
	for step in 0..steps {
		a.update_derived();
		b.update_derived();
		if a.state_hash() != b.state_hash() || a.is_terminal() != b.is_terminal() {
			return Err(format!("diverged after {step} actions"));
		}
		if a.is_terminal() {
			return Ok(());
		}
		a.legal_actions(&mut la);
		b.legal_actions(&mut lb);
		if la != lb {
			return Err(format!("legal actions differ after {step} actions"));
		}
		let act = la[x.below(la.len())];
		a.step(act).map_err(|e| format!("{e:?}"))?;
		b.step(act).map_err(|e| format!("{e:?}"))?;
	}
	a.update_derived();
	b.update_derived();
	if a.state_hash() == b.state_hash() {
		Ok(())
	} else {
		Err("diverged at the end".into())
	}
}

/// If `a` and `b` have the same canonical state, they must hash alike and
/// have the same future; whether they had the same canon.
fn same_canon_same_hash(a: &Game, b: &Game, x: &mut Xorshift) -> bool {
	let ((ha, ca), (hb, cb)) = (hashed(a), hashed(b));
	if ca != cb {
		return false;
	}
	assert_eq!(ha, hb, "equal canons, different hashes");
	same_future(a, b, x, 300).expect("equal canons, equal futures");
	true
}

fn shop_id(c: &AnyCard) -> u32 {
	match c {
		AnyCard::Card(c) => c.core.id,
		AnyCard::Playing(c) => c.core.id,
	}
}

/// Buys the shop cards with ids `first` then `second`.
fn buy_in_order(g: &Game, first: u32, second: u32) -> Option<Game> {
	let mut g = g.clone();
	for id in [first, second] {
		let i = g.areas.shop_jokers.iter().position(|c| shop_id(c) == id)?;
		g.step(Action::BuyShopCard(u8::try_from(i).ok()?)).ok()?;
	}
	Some(g)
}

#[test]
fn equal_hash_means_equal_future() {
	let mut pairs = 0usize;
	let mut tried = 0usize;
	let mut fut = Xorshift::new(0x5eed);
	walk(|g, x, _| {
		// (a) two purchases in either order, the cards going to different
		// areas (a joker and a consumable), so their order is not kept.
		if g.flow.phase == Phase::Shop && tried < 4000 {
			let ids: Vec<(u32, bool)> = g
				.areas
				.shop_jokers
				.iter()
				.map(|c| match c {
					AnyCard::Card(c) => (c.core.id, c.kind.is_consumable()),
					AnyCard::Playing(c) => (c.core.id, false),
				})
				.collect();
			for &(i, ci) in &ids {
				for &(j, cj) in &ids {
					if i < j && ci != cj {
						tried += 1;
						let (Some(ab), Some(ba)) = (buy_in_order(g, i, j), buy_in_order(g, j, i))
						else {
							continue;
						};
						if ab.state_hash() == ba.state_hash() {
							same_future(&ab, &ba, &mut fut, 300)
								.expect("equal hashes, equal futures");
							pairs += 1;
						}
					}
				}
			}
		}
		// (b) a joker moved and moved back, against nothing done.
		if g.areas.jokers.len() >= 2 && x.below(8) == 0 {
			let mut moved = g.clone();
			let ok = moved.step(Action::MoveJoker { from: 0, to: 1 }).is_ok()
				&& moved.step(Action::MoveJoker { from: 1, to: 0 }).is_ok();
			if ok && same_canon_same_hash(g, &moved, &mut fut) {
				pairs += 1;
			}
		}
		// (c) the hand sorted by suit and then by rank, against sorted by
		// rank at once: other orders of the hand's cards on the way.
		if g.flow.phase == Phase::Round && g.areas.hand.cards.len() >= 2 && x.below(4) == 0 {
			let mut direct = g.clone();
			let mut around = g.clone();
			let ok = direct.step(Action::SortHand(HandSort::Rank)).is_ok()
				&& around.step(Action::SortHand(HandSort::Suit)).is_ok()
				&& around.step(Action::SortHand(HandSort::Rank)).is_ok();
			if ok && same_canon_same_hash(&direct, &around, &mut fut) {
				pairs += 1;
			}
		}
	});
	assert!(
		pairs >= 20,
		"too few equal-hash pairs: widen the search ({pairs})"
	);
}

#[test]
fn booster_slots_never_share_a_hash() {
	use sim::data::ALL_BOOSTERS;
	use sim::game::PackSlot;

	let mut slots = vec![PackSlot::Unrolled, PackSlot::Opened];
	slots.extend(ALL_BOOSTERS.map(PackSlot::Offered));
	let mut seen: HashMap<u64, [PackSlot; 2]> = HashMap::new();
	let mut g = Game::new_run("SLOTS", Back::Red, Stake::White);
	for &a in &slots {
		for &b in &slots {
			g.shop.booster_slots = [a, b];
			if let Some(old) = seen.insert(g.state_hash(), [a, b]) {
				panic!("{old:?} and {:?} share a hash", [a, b]);
			}
		}
	}
}

type Mutation = (&'static str, fn(&mut Game) -> bool);

/// One change to a field of each family the hash reads; it returns whether
/// the state has the field to change.
const MUTATIONS: &[Mutation] = &[
	("deck card perma_bonus", |g| {
		g.areas
			.deck
			.first_mut()
			.map(|c| c.perma_bonus += 1.0)
			.is_some()
	}),
	("deck card times_played", |g| {
		g.areas
			.deck
			.first_mut()
			.map(|c| c.times_played += 1)
			.is_some()
	}),
	("deck card edition", |g| {
		g.areas
			.deck
			.first_mut()
			.map(|c| c.core.edition = Some(Edition::Foil))
			.is_some()
	}),
	("deck order", |g| {
		g.areas.deck.len() >= 2 && {
			g.areas.deck.swap(0, 1);
			true
		}
	}),
	("hand card forced", |g| {
		g.areas
			.hand
			.cards
			.first_mut()
			.map(|c| c.forced_selection ^= true)
			.is_some()
	}),
	("discard card debuff", |g| {
		g.areas
			.discard
			.first_mut()
			.map(|c| c.core.debuff ^= true)
			.is_some()
	}),
	("hand order", |g| {
		g.areas.hand.order = match g.areas.hand.order {
			HandSort::Rank => HandSort::Suit,
			HandSort::Suit => HandSort::Rank,
		};
		true
	}),
	("hand limit", |g| {
		g.areas.hand.limit.limit += 1.0;
		true
	}),
	("joker limit real", |g| {
		g.areas.limits.jokers.real += 1.0;
		true
	}),
	("joker mult", |g| {
		g.areas
			.jokers
			.first_mut()
			.map(|c| c.ab.mult += 1.0)
			.is_some()
	}),
	("joker x_mult", |g| {
		g.areas
			.jokers
			.first_mut()
			.map(|c| c.ab.x_mult += 1.0)
			.is_some()
	}),
	("joker eternal", |g| {
		g.areas
			.jokers
			.first_mut()
			.map(|c| {
				c.ab.sticker = if c.ab.eternal() {
					None
				} else {
					Some(Sticker::Eternal)
				};
			})
			.is_some()
	}),
	("joker cost", |g| {
		g.areas
			.jokers
			.first_mut()
			.map(|c| c.core.cost += 1.0)
			.is_some()
	}),
	("joker order", |g| {
		g.areas.jokers.len() >= 2 && {
			g.areas.jokers.swap(0, 1);
			true
		}
	}),
	("consumable extra_value", |g| {
		g.areas
			.consumables
			.first_mut()
			.map(|c| c.ab.extra_value += 1.0)
			.is_some()
	}),
	("shop card cost", |g| {
		g.areas
			.shop_jokers
			.first_mut()
			.map(|c| match c {
				AnyCard::Card(c) => c.core.cost += 1.0,
				AnyCard::Playing(c) => c.core.cost += 1.0,
			})
			.is_some()
	}),
	("shop voucher", |g| {
		g.areas
			.shop_vouchers
			.first_mut()
			.map(|c| c.core.cost += 1.0)
			.is_some()
	}),
	("shop booster", |g| {
		g.areas
			.shop_boosters
			.first_mut()
			.map(|c| c.core.cost += 1.0)
			.is_some()
	}),
	("pack card", |g| {
		g.areas
			.pack_cards
			.first_mut()
			.map(|c| match c {
				AnyCard::Card(c) => c.core.cost += 1.0,
				AnyCard::Playing(c) => c.core.cost += 1.0,
			})
			.is_some()
	}),
	("joker buffer", |g| {
		g.areas.joker_buffer += 1.0;
		true
	}),
	("next sort id", |g| {
		g.areas.next_sort_id += 1;
		true
	}),
	("dollars", |g| {
		g.run.dollars += 1.0;
		true
	}),
	("ante", |g| {
		g.run.ante += 1;
		true
	}),
	("run earned", |g| {
		g.run.earned += 1.0;
		true
	}),
	("last hand score", |g| {
		g.run.last_hand_score += 1.0;
		true
	}),
	("blinds cleared", |g| {
		g.run.blinds_cleared += 1;
		true
	}),
	("round chips", |g| {
		g.round.chips += 1.0;
		true
	}),
	("hands left", |g| {
		g.round.hands_left += 1.0;
		true
	}),
	("temp handsize", |g| {
		g.round.temp_handsize = Some(g.round.temp_handsize.unwrap_or(0.0) + 1.0);
		true
	}),
	("idol suit", |g| {
		g.round.idol_card.suit = if g.round.idol_card.suit == Suit::Hearts {
			Suit::Spades
		} else {
			Suit::Hearts
		};
		true
	}),
	("mail rank", |g| {
		g.round.mail_rank.rank = if g.round.mail_rank.rank == Rank::Ace {
			Rank::King
		} else {
			Rank::Ace
		};
		true
	}),
	("castle suit", |g| {
		g.round.castle_suit = if g.round.castle_suit == Suit::Hearts {
			Suit::Spades
		} else {
			Suit::Hearts
		};
		true
	}),
	("blind chips", |g| {
		g.blind.chips += 1.0;
		true
	}),
	("blind disabled", |g| {
		g.blind.disabled ^= true;
		true
	}),
	("blind hands_sub", |g| {
		g.blind.hands_sub += 1.0;
		true
	}),
	("boss rerolled", |g| {
		g.blind_select.boss_rerolled ^= true;
		true
	}),
	("skip tag", |g| {
		g.blind_select.skip_tags.small = match g.blind_select.skip_tags.small {
			Some(TagKind::Rare) => Some(TagKind::Investment),
			_ => Some(TagKind::Rare),
		};
		true
	}),
	("bosses used", |g| {
		g.blind_select.bosses_used[BlindKind::Hook] += 1;
		true
	}),
	("reroll cost", |g| {
		g.shop.reroll_cost += 1.0;
		true
	}),
	("tarot rate", |g| {
		g.shop.tarot_rate += 1.0;
		true
	}),
	("shop open", |g| {
		g.shop.open ^= true;
		true
	}),
	("voucher seen", |g| {
		g.shop.voucher_seen ^= true;
		true
	}),
	("pack size", |g| {
		g.pack.size += 1;
		true
	}),
	("pack choices", |g| {
		g.pack.choices = Some(g.pack.choices.map_or(1, |c| c + 1));
		true
	}),
	("hand level", |g| {
		g.hands[HandType::Pair].level += 1.0;
		true
	}),
	("hand played this round", |g| {
		g.hands[HandType::Flush].played_this_round += 1.0;
		true
	}),
	("tag held", |g| {
		g.tags
			.held
			.first_mut()
			.map(|t| t.triggered ^= true)
			.is_some()
	}),
	("tag next id", |g| {
		g.tags.next_id += 1;
		true
	}),
	("history gros michel", |g| {
		g.history.gros_michel_extinct ^= true;
		true
	}),
	("history tarot usage", |g| {
		g.history.consumable_usage_tarot += 1.0;
		true
	}),
	("history last hand", |g| {
		g.history.last_hand_played = Some(if g.history.last_hand_played == Some(HandType::Pair) {
			HandType::Flush
		} else {
			HandType::Pair
		});
		true
	}),
	("setup endless", |g| {
		g.setup.endless ^= true;
		true
	}),
	("setup no_interest", |g| {
		g.setup.modifiers.no_interest ^= true;
		true
	}),
	("setup starting hands", |g| {
		g.setup.starting_params.hands += 1.0;
		true
	}),
	("flow state_complete", |g| {
		g.flow.state_complete ^= true;
		true
	}),
	("rng stream", |g| {
		g.rng.seed_str("a stream the walk never uses");
		true
	}),
];

#[test]
fn every_hashed_field_family_changes_the_hash() {
	let mut applied = vec![0usize; MUTATIONS.len()];
	walk(|g, x, _| {
		if x.below(6) != 0 {
			return;
		}
		let base = g.state_hash();
		for (i, (name, mutate)) in MUTATIONS.iter().enumerate() {
			let mut c = g.clone();
			if mutate(&mut c) {
				assert_ne!(c.state_hash(), base, "changing {name} left the hash alone");
				applied[i] += 1;
			}
		}
	});
	for ((name, _), n) in MUTATIONS.iter().zip(&applied) {
		assert!(*n > 0, "no state had a field to change for {name}");
	}
}

/// What the hash leaves out on purpose changes nothing: the reorder count
/// (and the tracing, a no-op without `trace-keys`).
#[test]
fn what_the_hash_leaves_out_does_not_change_it() {
	walk(|g, _, _| {
		let mut c = g.clone();
		c.flow.rearranges = c.flow.rearranges.wrapping_add(5);
		c.set_tracing(false);
		assert_eq!(c.state_hash(), g.state_hash());
	});
}

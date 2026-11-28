//! `Game::state_hash`: equal states hash alike (clones, canonically equal
//! states reached by different paths), different states do not, and equal
//! hashes mean equal futures.

use std::collections::HashMap;

use sim::canon::{self, Canon};
use sim::data::Back;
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
fn walk(mut visit: impl FnMut(&mut Game, &mut Xorshift)) {
	let mut buf = Vec::new();
	for i in 0..GAMES {
		let mut g = new_game(i);
		let mut x = Xorshift::new((i + 1).wrapping_mul(SEED_MIX));
		visit(&mut g, &mut x);
		for _ in 0..STEP_CAP {
			if g.is_terminal() {
				break;
			}
			let a = choose(&g, &mut x, &mut buf);
			g.step(a).expect("a legal action steps");
			visit(&mut g, &mut x);
		}
	}
}

#[test]
fn clone_has_equal_hash() {
	walk(|g, _| assert_eq!(g.clone().state_hash(), g.state_hash()));
}

#[test]
fn different_canon_never_shares_hash() {
	let mut seen: HashMap<u64, Canon> = HashMap::new();
	let mut distinct = 0usize;
	walk(|g, _| {
		let h = g.state_hash();
		let c = canon::from_sim(g);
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
	walk(|g, _| {
		let h = g.state_hash();
		let c = canon::from_sim(g);
		// A new game starts the chain over: the first state of each.
		if g.areas.deck.len() == 52 && g.run.ante == 1 && g.run.round == 0 {
			prev = None;
		}
		if let Some((ph, pc)) = &prev
			&& *pc != c
		{
			assert_ne!(*ph, h, "the canon changed but the hash did not");
			changes += 1;
		}
		prev = Some((h, c));
	});
	assert!(changes > 1_000, "too few changes: {changes}");
}

/// Whether `a` and `b` stay in step: the same hash, the same terminality
/// and the same legal actions after every one of `steps` random actions.
fn same_future(a: &Game, b: &Game, x: &mut Xorshift, steps: usize) -> Result<(), String> {
	let (mut a, mut b) = (a.clone(), b.clone());
	let (mut la, mut lb) = (Vec::new(), Vec::new());
	for step in 0..steps {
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
	if a.state_hash() == b.state_hash() {
		Ok(())
	} else {
		Err("diverged at the end".into())
	}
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
	walk(|g, x| {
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
			if ok && moved.state_hash() == g.state_hash() {
				same_future(g, &moved, &mut fut, 300).expect("equal hashes, equal futures");
				pairs += 1;
			}
		}
	});
	assert!(
		pairs >= 20,
		"too few equal-hash pairs: widen the search ({pairs})"
	);
}

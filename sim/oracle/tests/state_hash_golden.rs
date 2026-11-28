//! `Game::state_hash` against the canonical state on the golden trajectories
//! (the games `golden.rs` plays): states with equal canons must hash alike.
//! A canon is taken after the derived joker values are refreshed
//! (`update_derived`), so the hash is taken at the same point.

use std::collections::HashMap;

use oracle::policy::Policy;
use sim::canon::{self, Canon};
use sim::data::Back;
use sim::game::Game;
use sim::{Action, Stake, num};

const GAMES: u64 = 200;
const STEPS: usize = 300;

fn hashed(g: &Game) -> (u64, Canon) {
	let mut c = g.clone();
	let canon = canon::from_sim(&mut c);
	(c.state_hash(), canon)
}

#[test]
fn equal_canons_hash_alike_on_the_golden_trajectories() {
	let backs: Vec<Back> = Back::simulated().collect();
	let mut by_canon: HashMap<Canon, u64> = HashMap::new();
	let (mut states, mut twins) = (0usize, 0usize);
	for n in 0..GAMES {
		let back = backs[num::pick(n, backs.len())];
		let stake = Stake::ALL[num::pick(n, Stake::ALL.len())];
		let mut g = Game::new_run(&format!("GOLD{n:04}"), back, stake);
		let mut policy = Policy::for_game(n, 0.1);
		for _ in 0..STEPS {
			let (h, c) = hashed(&g);
			if let Some(&old) = by_canon.get(&c) {
				assert_eq!(old, h, "game {n}: equal canons, different hashes");
			}
			by_canon.insert(c.clone(), h);
			states += 1;
			// The same canonical state by a roundabout way.
			if g.areas.jokers.len() >= 2 {
				let mut moved = g.clone();
				if moved.step(Action::MoveJoker { from: 0, to: 1 }).is_ok()
					&& moved.step(Action::MoveJoker { from: 1, to: 0 }).is_ok()
				{
					let (h2, c2) = hashed(&moved);
					assert_eq!(c, c2, "game {n}: moving a joker back changed the canon");
					assert_eq!(h, h2, "game {n}: equal canons, different hashes");
					twins += 1;
				}
			}
			let Some(command) = policy.next(&g) else {
				break;
			};
			command
				.apply(&mut g)
				.expect("the golden policy plays legal commands");
		}
	}
	assert!(states > 5_000, "only {states} states");
	assert!(twins > 100, "only {twins} roundabout pairs");
}

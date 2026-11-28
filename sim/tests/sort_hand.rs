//! The real game has a sort button only while selecting a hand: every pack
//! state removes `G.buttons`, so a sort in a pack with a drawn hand (Arcana,
//! Spectral) is not something a player can do. `CardArea:sort` stores the
//! order and later draws use it, so allowing it would reach states the game
//! cannot.

use sim::actions::ActionError;
use sim::data::{Back, Joker};
use sim::game::HandSort;
use sim::inject::Inject;
use sim::{Action, Game, Phase, Stake};

#[test]
fn sorting_the_hand_is_only_possible_in_a_round() {
	let mut g = Game::new_run("H28D9", Back::Red, Stake::White);
	g.inject(Inject::joker(Joker::Stuntman));
	g.inject(Inject::joker(Joker::MerryAndy));
	for code in ["select", "play 12", "cash_out"] {
		let action: Action = code.parse().unwrap();
		g.step(action).unwrap();
	}
	assert_eq!(g.flow.phase, Phase::Shop);
	assert_eq!(g.check(Action::SortHand(HandSort::Suit)), Err(ActionError::WrongPhase));
	g.step("open 1".parse().unwrap()).unwrap();
	assert_eq!(g.flow.phase, Phase::Pack);
	assert!(!g.areas.hand.cards.is_empty(), "an Arcana or Spectral pack draws a hand");
	for order in [HandSort::Suit, HandSort::Rank] {
		assert_eq!(g.check(Action::SortHand(order)), Err(ActionError::WrongPhase));
	}
	// Moving a hand card is a drag, which the game allows there.
	assert_eq!(g.check(Action::MoveHand { from: 0, to: 1 }), Ok(()));
	let mut g = Game::new_run("H28D9", Back::Red, Stake::White);
	g.step(Action::SelectBlind).unwrap();
	assert_eq!(g.check(Action::SortHand(HandSort::Suit)), Ok(()));
}

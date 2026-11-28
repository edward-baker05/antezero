//! [`Game::state_hash`]: a 64-bit hash of everything that can change what
//! the game does next.
//!
//! [`canon::from_sim`](crate::canon::from_sim) names the whole state, but as
//! strings, which is far too slow for a search's transposition table. This
//! reads the same fields straight out of the structs. Each struct is taken
//! apart without `..`, so a field added to one fails to compile here until it
//! is hashed or left out on purpose.
//!
//! Left out, because no later action reads them:
//! * `rng.trace`: the diagnostic timeline.
//! * `PseudoRandom::draws`: a counter nothing reads (the observation only
//!   takes differences of it).
//! * `Flow::rearranges`: observation only, per its doc comment. Note that
//!   [`obs::ops`](crate::obs::ops) reads it to decide whether to offer
//!   reorders, so a consumer of those ops (the network prior) sees different
//!   candidate sets from two states this hash merges. `step`'s futures are
//!   the same.
//! * the event timers: `begin_action` resets them, and `G.ACC` is 0 at every
//!   decision point.
//!
//! The event queue is included. It is empty at a decision point, so only
//! its length goes in then; events still queued go in by their `Debug` text.
//!
//! Derived joker values (the Steel and Stone tallies, Swashbuckler and the
//! like) are hashed as stored. The game refreshes them every frame, the
//! simulator on demand ([`Game::update_derived`]), so two states with the
//! same [`canon::from_sim`](crate::canon::from_sim) (which refreshes first)
//! can hash differently if one is stale. That splits a transposition, it
//! never merges two different states. Call `update_derived` before hashing
//! to get one hash per canonical state.

use std::fmt;
use std::hash::{Hash, Hasher};

use crate::areas::{Areas, Hand, Limit, Limits};
use crate::card::{Ability, AnyCard, Card, CardCore, PlayingCard, Sticker};
use crate::data::ALL_BLINDS;
use crate::game::{
	Blind, BlindSelect, Flow, Game, HandLevel, HandLevels, History, IdolCard, MailRank, Modifiers,
	OpenPack, OrbitalChoices, PackSlot, PackState, Round, Run, Setup, Shop, SkipTags,
	StartingParams, Tag, Tags,
};

/// Marks `None` of an `Option<f64>`: a NaN [`Mix::float`] never writes.
const NONE_MARK: u64 = 0x7ff8_0000_0000_0001;
/// What every NaN is hashed as, like `canon_number` prints every NaN alike.
const NAN_BITS: u64 = 0x7ff8_0000_0000_0000;
const K0: u64 = 0x9e37_79b9_7f4a_7c15;
const K1: u64 = 0xd6e8_feb8_6659_fd93;
const K2: u64 = 0xa076_1d64_78bd_642f;

/// The multiply-and-fold step of wyhash.
#[inline]
fn mum(a: u64, b: u64) -> u64 {
	let t = u128::from(a ^ K0) * u128::from(b ^ K1);
	#[expect(clippy::cast_possible_truncation, reason = "folding the halves")]
	let (lo, hi) = (t as u64, (t >> 64) as u64);
	lo ^ hi
}

/// Mixes two words into one that does not depend on their order in a sum of
/// such words: how the unordered stream table is hashed.
#[inline]
pub(crate) fn pair(a: u64, b: u64) -> u64 {
	mum(mum(a, K2), b)
}

/// A float as the canonical state sees it: the bits, but one value for every
/// NaN (`canon_number` writes `nan` for all of them) and `-0.0` apart from
/// `0.0` (it writes `-0`).
#[inline]
pub(crate) fn float_bits(v: f64) -> u64 {
	if v.is_nan() { NAN_BITS } else { v.to_bits() }
}

/// `vs` as one word, 0 when they are all `+0.0`. Pairs are mixed on their
/// own first, so the multiplications overlap.
#[inline]
fn floats_digest<const N: usize>(vs: [f64; N]) -> u64 {
	if vs.iter().fold(0, |acc, v| acc | v.to_bits()) == 0 {
		return 0;
	}
	let mut d = 1;
	for pair in vs.chunks(2) {
		let lo = float_bits(pair[0]);
		let hi = pair.get(1).map_or(0, |&v| float_bits(v));
		d = mum(d, mum(lo, hi));
	}
	d
}

/// The running hash.
#[derive(Clone, Debug)]
pub(crate) struct Mix(u64);

impl Mix {
	pub(crate) fn new() -> Mix {
		Mix(0x243f_6a88_85a3_08d3)
	}

	#[inline]
	pub(crate) fn word(&mut self, x: u64) {
		self.0 = mum(self.0, x);
	}

	/// `N` floats as one word: 0 for the common case of all `+0.0`.
	#[inline]
	fn floats<const N: usize>(&mut self, vs: [f64; N]) {
		self.word(floats_digest(vs));
	}

	#[inline]
	fn opt_float(&mut self, v: Option<f64>) {
		self.word(v.map_or(NONE_MARK, float_bits));
	}

	fn finish_word(&self) -> u64 {
		mum(self.0, K2)
	}
}

impl Hasher for Mix {
	fn finish(&self) -> u64 {
		self.finish_word()
	}

	fn write(&mut self, bytes: &[u8]) {
		let (chunks, rest) = bytes.as_chunks::<8>();
		for c in chunks {
			self.word(u64::from_le_bytes(*c));
		}
		let mut tail = [0u8; 8];
		tail[..rest.len()].copy_from_slice(rest);
		self.word(u64::from_le_bytes(tail) ^ ((rest.len() as u64) << 56));
	}

	#[inline]
	fn write_u8(&mut self, x: u8) {
		self.word(u64::from(x));
	}

	#[inline]
	fn write_u16(&mut self, x: u16) {
		self.word(u64::from(x));
	}

	#[inline]
	fn write_u32(&mut self, x: u32) {
		self.word(u64::from(x));
	}

	#[inline]
	fn write_u64(&mut self, x: u64) {
		self.word(x);
	}

	#[inline]
	fn write_usize(&mut self, x: usize) {
		self.word(x as u64);
	}

	#[inline]
	fn write_isize(&mut self, x: isize) {
		self.word(x.cast_unsigned() as u64);
	}
}

/// Event text goes in as it is printed.
impl fmt::Write for Mix {
	fn write_str(&mut self, s: &str) -> fmt::Result {
		self.write(s.as_bytes());
		Ok(())
	}
}

/// Small values packed into one word, `n` bits apart.
#[derive(Default)]
struct Pack {
	word: u64,
	shift: u32,
}

impl Pack {
	/// Adds `bits` low bits of `x`.
	#[inline]
	fn put(&mut self, x: u64, bits: u32) {
		self.word |= x << self.shift;
		self.shift += bits;
	}

	#[inline]
	fn flag(&mut self, b: bool) {
		self.put(u64::from(b), 1);
	}

	/// A fieldless enum or the lack of one, in a byte.
	#[inline]
	fn byte(&mut self, x: Option<u8>) {
		self.put(x.map_or(0, |v| u64::from(v) + 1), 8);
	}
}

fn core_flags(c: &CardCore, p: &mut Pack) {
	let CardCore {
		id: _,
		edition,
		debuff,
		face_down,
		base_cost: _,
		extra_cost: _,
		cost: _,
		sell_cost: _,
		couponed,
		hands_played_at_create: _,
		added_to_deck,
	} = c;
	p.byte(edition.map(|e| e as u8));
	p.flag(*debuff);
	p.flag(*face_down);
	p.flag(*couponed);
	p.flag(*added_to_deck);
}

fn core_numbers(c: &CardCore) -> (u64, [f64; 5]) {
	(
		u64::from(c.id),
		[
			c.base_cost,
			c.extra_cost,
			c.cost,
			c.sell_cost,
			c.hands_played_at_create,
		],
	)
}

/// One playing card as a word of its own, so a pile's cards are mixed
/// side by side and chained only once each.
fn playing_card(card: &PlayingCard) -> u64 {
	let PlayingCard {
		core: cc,
		suit,
		rank,
		orig_suit,
		enhancement,
		seal,
		perma_bonus,
		forced_selection,
		played_this_ante,
		wheel_flipped,
		times_played,
		shattered,
		destroyed,
		lucky_trigger,
		vampired,
	} = card;
	let mut p = Pack::default();
	p.byte(Some(*suit as u8));
	p.byte(Some(*rank as u8));
	p.byte(Some(*orig_suit as u8));
	p.byte(Some(*enhancement as u8));
	p.byte(seal.map(|s| s as u8));
	core_flags(cc, &mut p);
	for b in [
		forced_selection,
		played_this_ante,
		wheel_flipped,
		shattered,
		destroyed,
		lucky_trigger,
		vampired,
	] {
		p.flag(*b);
	}
	let (id, nums) = core_numbers(cc);
	let [base, extra, cost, sell, created] = nums;
	let w = mum(p.word, id | u64::from(*times_played) << 32);
	let fl = floats_digest([base, extra, cost, sell, created, *perma_bonus]);
	if fl == 0 { w } else { mum(w, fl) }
}

fn ability(a: &Ability) -> u64 {
	let Ability {
		mult,
		x_mult,
		extra_value,
		chips,
		dollars,
		extra,
		invis_rounds,
		yorick_discards,
		caino_xmult,
		loyalty_remaining,
		to_do,
		sticker,
		rental,
		steel_tally,
		stone_tally,
		nine_tally,
		driver_tally,
		money,
	} = a;
	let mut p = Pack::default();
	p.byte(to_do.map(|t| t as u8));
	p.flag(*rental);
	match sticker {
		None => p.put(0, 2),
		Some(Sticker::Eternal) => p.put(1, 2),
		Some(Sticker::Perishable { .. }) => p.put(2, 2),
	}
	let tally = match sticker {
		Some(Sticker::Perishable { tally }) => float_bits(*tally),
		_ => 0,
	};
	let w = mum(p.word, tally);
	let fl = floats_digest([
		*mult,
		*x_mult,
		*extra_value,
		*chips,
		*dollars,
		*extra,
		*invis_rounds,
		*yorick_discards,
		*caino_xmult,
		*loyalty_remaining,
		*steel_tally,
		*stone_tally,
		*nine_tally,
		*driver_tally,
		*money,
	]);
	if fl == 0 { w } else { mum(w, fl) }
}

fn card(c: &Card) -> u64 {
	let Card {
		core: cc,
		kind,
		ab,
		getting_sliced,
		temp_edition,
		booster_slot,
		queue_negative_removal,
		ankh_deletable,
	} = c;
	let mut k = Mix::new();
	kind.hash(&mut k);
	let mut p = Pack::default();
	core_flags(cc, &mut p);
	p.byte(*booster_slot);
	for b in [
		getting_sliced,
		temp_edition,
		queue_negative_removal,
		ankh_deletable,
	] {
		p.flag(*b);
	}
	let (id, nums) = core_numbers(cc);
	let w = mum(mum(k.0, p.word), id);
	let fl = floats_digest(nums);
	let w = if fl == 0 { w } else { mum(w, fl) };
	mum(w, ability(ab))
}

fn any_card(c: &AnyCard) -> u64 {
	match c {
		AnyCard::Playing(c) => mum(playing_card(c), 1),
		AnyCard::Card(c) => card(c),
	}
}

/// An area's cards in order: each card's own digest, chained.
fn cards<C>(h: &mut Mix, area: &[C], digest: impl Fn(&C) -> u64) {
	h.word(area.len() as u64);
	for c in area {
		h.word(digest(c));
	}
}

fn limit(h: &mut Mix, l: &Limit) {
	let Limit { limit, real } = l;
	h.floats([*limit, *real]);
}

fn areas(h: &mut Mix, a: &Areas) {
	let Areas {
		deck,
		hand,
		play,
		discard,
		jokers,
		consumables,
		limits,
		shop_jokers,
		shop_vouchers,
		shop_boosters,
		pack_cards,
		joker_buffer,
		consumable_buffer,
		consumed,
		next_sort_id,
	} = a;
	cards(h, deck, playing_card);
	let Hand {
		cards: hand_cards,
		limit: hand_limit,
		order,
	} = hand;
	cards(h, hand_cards, playing_card);
	limit(h, hand_limit);
	order.hash(h);
	cards(h, play, playing_card);
	cards(h, discard, playing_card);
	cards(h, jokers, card);
	cards(h, consumables, card);
	let Limits {
		jokers: joker_limit,
		consumables: consumable_limit,
	} = limits;
	limit(h, joker_limit);
	limit(h, consumable_limit);
	cards(h, shop_jokers, any_card);
	cards(h, shop_vouchers, card);
	cards(h, shop_boosters, card);
	cards(h, pack_cards, any_card);
	h.floats([*joker_buffer, *consumable_buffer]);
	cards(h, consumed, card);
	h.word(u64::from(*next_sort_id));
}

fn flow(h: &mut Mix, f: Flow) {
	let Flow {
		phase,
		state,
		state_complete,
		scored,
		hand_text_cleared,
		end_round_pending,
		rearranges: _,
	} = f;
	let mut p = Pack::default();
	p.byte(Some(phase as u8));
	p.byte(Some(state as u8));
	p.flag(state_complete);
	p.flag(scored);
	p.flag(hand_text_cleared);
	p.flag(end_round_pending);
	h.word(p.word);
}

fn setup(h: &mut Mix, s: &Setup) {
	let Setup {
		back,
		stake,
		modifiers,
		starting_params,
		win_ante,
		endless,
		steamodded,
	} = s;
	let mut p = Pack::default();
	p.byte(Some(*back as u8));
	p.byte(Some(*stake as u8));
	p.flag(*endless);
	p.flag(*steamodded);
	h.word(p.word);
	h.word(u64::from(win_ante.cast_unsigned()));
	// The rules the deck and stake set; a caller may still change them.
	let Modifiers {
		no_blind_reward,
		scaling,
		enable_eternals_in_shop,
		enable_perishables_in_shop,
		enable_rentals_in_shop,
		no_interest,
		money_per_hand,
		money_per_discard,
	} = modifiers;
	let mut p = Pack::default();
	for b in no_blind_reward {
		p.flag(*b);
	}
	p.byte(Some(*scaling as u8));
	p.flag(*enable_eternals_in_shop);
	p.flag(*enable_perishables_in_shop);
	p.flag(*enable_rentals_in_shop);
	p.flag(*no_interest);
	h.word(p.word);
	h.opt_float(*money_per_hand);
	h.opt_float(*money_per_discard);
	let StartingParams {
		dollars,
		hand_size,
		discards,
		hands,
		reroll_cost,
		joker_slots,
		ante_scaling,
		consumable_slots,
		no_faces,
		erratic_suits_and_ranks,
	} = starting_params;
	h.word(u64::from(*no_faces) | u64::from(*erratic_suits_and_ranks) << 1);
	h.floats([
		*dollars,
		*hand_size,
		*discards,
		*hands,
		*reroll_cost,
		*joker_slots,
		*ante_scaling,
		*consumable_slots,
	]);
}

fn run(h: &mut Mix, r: &Run) {
	let Run {
		ante,
		round,
		dollars,
		dollar_buffer,
		interest_cap,
		interest_amount,
		bankrupt_at,
		rental_rate,
		perishable_rounds,
		ecto_minus,
		probabilities,
		hands_played,
		unused_discards,
		skips,
		starting_deck_size,
		blinds_cleared,
		won,
		win_notified,
		last_hand_score,
		last_hand_chips,
		last_hand_mult,
		last_hand_blind,
		earned,
	} = r;
	let mut p = Pack::default();
	p.put(u64::from(ante.cast_unsigned()), 32);
	p.put(u64::from(round.cast_unsigned()), 32);
	h.word(p.word);
	let mut p = Pack::default();
	p.put(u64::from(*blinds_cleared), 32);
	p.flag(*won);
	p.flag(*win_notified);
	h.word(p.word);
	h.floats([
		*dollars,
		*dollar_buffer,
		*interest_cap,
		*interest_amount,
		*bankrupt_at,
		*rental_rate,
		*perishable_rounds,
		*ecto_minus,
		*probabilities,
		*hands_played,
		*unused_discards,
		*skips,
		*starting_deck_size,
		*last_hand_score,
		*last_hand_chips,
		*last_hand_mult,
		*last_hand_blind,
		*earned,
	]);
}

fn history(h: &mut Mix, x: &History) {
	let History {
		locked,
		locked_tags,
		used_jokers,
		used_vouchers,
		planets_used,
		gros_michel_extinct,
		consumable_usage_tarot,
		consumable_usage_planet,
		consumable_usage_spectral,
		last_tarot_planet,
		last_hand_played,
	} = x;
	locked.hash(h);
	locked_tags.hash(h);
	used_jokers.hash(h);
	used_vouchers.hash(h);
	planets_used.hash(h);
	h.word(u64::from(*gros_michel_extinct));
	h.floats([
		*consumable_usage_tarot,
		*consumable_usage_planet,
		*consumable_usage_spectral,
	]);
	last_tarot_planet.hash(h);
	last_hand_played.hash(h);
}

fn round(h: &mut Mix, r: &Round) {
	let Round {
		chips,
		hands_left,
		discards_left,
		hands_played,
		discards_used,
		cash_out,
		base_hands,
		base_discards,
		temp_handsize,
		bonus_next_hands,
		bonus_discards,
		idol_card: IdolCard {
			rank: idol_rank,
			suit: idol_suit,
			id: idol_id,
		},
		mail_rank: MailRank {
			rank: mail_rank_rank,
			id: mail_id,
		},
		ancient_suit,
		castle_suit,
		most_played_hand,
		facing_blind,
		last_blind_boss,
	} = r;
	let mut p = Pack::default();
	p.byte(Some(*idol_rank as u8));
	p.byte(Some(*idol_suit as u8));
	p.byte(idol_id.map(|r| r as u8));
	p.byte(Some(*mail_rank_rank as u8));
	p.byte(mail_id.map(|r| r as u8));
	p.byte(Some(*ancient_suit as u8));
	p.byte(Some(*castle_suit as u8));
	p.flag(*facing_blind);
	p.flag(*last_blind_boss);
	h.word(p.word);
	h.word(*most_played_hand as u64);
	h.floats([
		*chips,
		*hands_left,
		*discards_left,
		*hands_played,
		*discards_used,
		*cash_out,
		*base_hands,
		*base_discards,
		*bonus_next_hands,
		*bonus_discards,
	]);
	h.opt_float(*temp_handsize);
}

fn blind(h: &mut Mix, b: &Blind) {
	let Blind {
		kind,
		chips,
		dollars,
		mult,
		disabled,
		triggered,
		prepped,
		eye_hands,
		only_hand,
		discards_sub,
		hands_sub,
	} = b;
	let mut p = Pack::default();
	p.byte(kind.map(|k| k as u8));
	p.byte(only_hand.map(|k| k as u8));
	p.flag(*disabled);
	p.flag(*triggered);
	p.flag(*prepped);
	h.word(p.word);
	eye_hands.hash(h);
	h.floats([*chips, *dollars, *mult, *discards_sub, *hands_sub]);
}

fn blind_select(h: &mut Mix, b: &BlindSelect) {
	let BlindSelect {
		states,
		boss,
		skip_tags: SkipTags {
			small: skip_small,
			big: skip_big,
		},
		boss_rerolled,
		selected,
		on_deck,
		bosses_used,
	} = b;
	let mut p = Pack::default();
	for s in states {
		p.byte(Some(*s as u8));
	}
	p.byte(Some(*boss as u8));
	p.byte(skip_small.map(|t| t as u8));
	p.byte(skip_big.map(|t| t as u8));
	p.flag(*boss_rerolled);
	p.byte(selected.map(|k| k as u8));
	p.byte(on_deck.map(|s| s as u8));
	h.word(p.word);
	for pair in ALL_BLINDS.chunks(2) {
		let lo = u64::from(bosses_used[pair[0]]);
		let hi = pair.get(1).map_or(0, |&k| u64::from(bosses_used[k]));
		h.word(lo | hi << 32);
	}
}

fn shop(h: &mut Mix, s: &Shop) {
	let Shop {
		open,
		free,
		d6ed,
		reroll_cost,
		reroll_cost_increase,
		free_rerolls,
		base_reroll_cost,
		temp_reroll_cost,
		booster_slots,
		voucher,
		voucher_seen,
		joker_max,
		discount_percent,
		edition_rate,
		joker_rate,
		tarot_rate,
		planet_rate,
		spectral_rate,
		playing_card_rate,
		first_buffoon,
	} = s;
	let mut p = Pack::default();
	p.flag(*open);
	p.flag(*free);
	p.flag(*d6ed);
	p.flag(*voucher_seen);
	p.flag(*first_buffoon);
	p.byte(voucher.map(|v| v as u8));
	for slot in booster_slots {
		match slot {
			PackSlot::Unrolled => p.byte(Some(0)),
			PackSlot::Offered(b) => p.byte(Some(1 + *b as u8)),
			// `byte` stores one more than it is given, so 254 fills the byte.
			PackSlot::Opened => p.byte(Some(254)),
		}
	}
	h.word(p.word);
	h.floats([
		*reroll_cost,
		*reroll_cost_increase,
		*free_rerolls,
		*base_reroll_cost,
		*joker_max,
		*discount_percent,
		*edition_rate,
		*joker_rate,
		*tarot_rate,
		*planet_rate,
		*spectral_rate,
		*playing_card_rate,
	]);
	h.opt_float(*temp_reroll_cost);
}

fn pack(h: &mut Mix, x: PackState) {
	let PackState {
		open,
		size,
		choices,
	} = x;
	let mut p = Pack::default();
	p.put(u64::from(size), 8);
	p.byte(choices);
	match open {
		None => p.byte(None),
		Some(OpenPack { kind, interrupted }) => {
			p.byte(Some(kind as u8));
			p.byte(Some(interrupted as u8));
		}
	}
	h.word(p.word);
}

fn hands(h: &mut Mix, x: &HandLevels) {
	let mut visible = 0u64;
	for (i, l) in x.iter().enumerate() {
		visible |= u64::from(l.visible) << i;
	}
	h.word(visible);
	for l in x {
		let HandLevel {
			level,
			chips,
			mult,
			played,
			played_this_round,
			visible: _,
		} = *l;
		h.floats([level, chips, mult, played, played_this_round]);
	}
}

fn tags(h: &mut Mix, t: &Tags) {
	let Tags {
		held,
		next_id,
		orbital_choices,
	} = t;
	h.word(held.len() as u64);
	for t in held {
		let Tag {
			kind,
			triggered,
			orbital_hand,
			id,
		} = t;
		let mut p = Pack::default();
		p.byte(Some(*kind as u8));
		p.flag(*triggered);
		p.byte(orbital_hand.map(|k| k as u8));
		h.word(p.word | u64::from(*id) << 32);
	}
	h.word(u64::from(*next_id));
	h.word(orbital_choices.len() as u64);
	for OrbitalChoices { ante, hands } in orbital_choices {
		h.word(u64::from(ante.cast_unsigned()));
		hands.hash(h);
	}
}

/// [`Game::state_hash`].
pub(crate) fn state_hash(game: &Game) -> u64 {
	let Game {
		rng,
		events,
		setup: setup_rules,
		flow: flow_state,
		areas: card_areas,
		run: run_state,
		history: used,
		round: round_state,
		blind_select: ante_blinds,
		blind: active_blind,
		shop: shop_state,
		pack: pack_state,
		hands: levels,
		tags: held_tags,
	} = game;
	let mut h = Mix::new();
	rng.hash_into(&mut h);
	events.hash_into(&mut h);
	setup(&mut h, setup_rules);
	flow(&mut h, *flow_state);
	areas(&mut h, card_areas);
	run(&mut h, run_state);
	history(&mut h, used);
	round(&mut h, round_state);
	blind_select(&mut h, ante_blinds);
	blind(&mut h, active_blind);
	shop(&mut h, shop_state);
	pack(&mut h, *pack_state);
	hands(&mut h, levels);
	tags(&mut h, held_tags);
	h.finish()
}

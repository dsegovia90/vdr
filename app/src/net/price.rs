//! What each way into a room costs: the one place a price is worked out.
//!
//! A join holds a session to every way in (the main relay, its backup
//! relays, the room's hosts) and lets the library choose, at every viewer,
//! which way each of our broadcasts comes in. moq-net ranks the routes of one
//! broadcast by a link priority, then by cost, then by length, and a route's
//! cost is what its publisher offered it at plus the price of every link it
//! crosses (`routes.rs` pins each of these). Two prices are ours to set:
//!
//! - **A link's**, set by whoever dials the session, for both directions and
//!   for the session's whole life ([`link`]). moq-lite-07 refuses a link of
//!   nothing, so the cheapest is one.
//! - **An offer's**, set by the publisher per session through that session's
//!   gate, and changeable in place (`Claim::set_cost`, [`offer`]).
//!
//! | Way in | Its link | Our offer when it carries | Our offer as the spare |
//! |---|---|---|---|
//! | the host the call was moved to | 1 | 5 | 10 005 |
//! | the main relay | 2 | 10 | 10 010 |
//! | backup relay *r* (by tag) | 3 + *r* | 20 + *r* | 10 020 + *r* |
//! | host *r* (by endpoint id) | 100 + *r* | 40 + *r* | 10 040 + *r* |
//!
//! *r* is the way's place among the ways of its kind the join holds, in the
//! order everyone works out the same way (`backup::Way`), so the table keeps
//! that order: a moved call's host, the main relay, the backups by tag, the
//! hosts by id. A backup's 4 at most and a host's 8 at most, with room to
//! spare before the next row.
//!
//! **No two ways tie.** Every row is a range of its own and every way in it
//! a step of its own, so no two sessions of a join are ever priced the same.
//! The library gives an equal route that arrives later the path (pinned in
//! `routes.rs`, contrary to its docs), so two equal ways would trade a read
//! back and forth, moving an upload each time. A way added during the call
//! takes the next step no live way of its kind holds; it can then sit after
//! one dialled before it until either is dialled again, out of order but
//! never equal.
//!
//! **The links are what a viewer prefers; our offers are what we prefer.**
//! A host's link is dear (100 against a relay's few), so a viewer holding
//! both reads anyone through the relay, a host's own camera included, which
//! would otherwise be one hop away straight from the host and pulled from
//! it by every member. The host the call was moved to is dialled the
//! cheapest of all, below the relay, by everyone who follows the move: what
//! the host bridges to the relay is then dearer at each of them than the
//! same thing straight from the host, so the media goes through the host.
//! The price of a link is fixed for its session, so a move redials it.
//!
//! **The spare never carries while its carrier lives.** We offer our media
//! on one session (the carrier, picked by our own order and holds) and keep
//! a spare on the next ([`Role`]). The spare's offer is 10 000 more than any
//! carrier's, far above the dearest real route to us (a few hundred, through
//! two hosts), so every viewer, and every host bridging us, reads the
//! carrier while any route of it is left. Going through a host that bridges
//! two relays (3 or so links, under 250) beats our own spare on the far
//! relay (10 000 and up): that costs the host one upload, which is what a
//! host offers to do, and never doubles our own, which is usually the
//! weakest link in the room. The spare is there for when the carrier dies,
//! and is then re-priced in place to carry.
//!
//! **Priority is not used.** A link's priority ranks before any price, but
//! only a demotion counts (pinned). Demoting host links would make a viewer
//! pull our spare off a relay rather than read our carrier through a host it
//! holds whenever no relay route of the carrier is left (a moved call whose
//! host holds no backup, say): the spare carrying while the carrier lives.
//! Prices alone keep the order; priority is left for ranking participants
//! below dedicated relays once prices follow health.
//!
//! **Where health will come in.** [`offer`] is the one place an offer's
//! price is worked out, from the kind of way alone. Health-scaled pricing
//! changes it to scale a carrier's base by the node's measured health
//! (`net/health.rs`'s verdict for that relay, backup or host, which the join
//! already samples per session), and the join re-prices live offers when a
//! verdict changes (`Offer::reprice`, no redial). A link's price is fixed at
//! the dial, so it stays the kind's base.

/// The ceiling of a host's link above which nothing here goes: a host
/// costs this much to pull through, against a few through a relay.
pub(crate) const HOST_LINK: u64 = 100;

/// What a spare offer adds to its way's base: far above any real route to
/// us, and far below the library's ceiling, which marks a route going away.
pub(crate) const SPARE: u64 = 10_000;

/// Which way in a session is, for its price. A backup's and a host's step
/// is its place among the ways of its kind (see the module doc).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// The host the call has been moved to, dialled by someone who follows
    /// the move.
    Chosen,
    Main,
    Backup(u64),
    Host(u64),
}

/// What one offer of ours is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Role {
    /// It carries our media.
    Carrier,
    /// It waits, priced out of use, for the carrier to go.
    Spare,
}

/// The price of a session's link to a way of `kind`, set as it is dialled.
pub(crate) fn link(kind: Kind) -> u64 {
    match kind {
        Kind::Chosen => 1,
        Kind::Main => 2,
        Kind::Backup(step) => 3 + step,
        Kind::Host(step) => HOST_LINK + step,
    }
}

/// The price we offer our media at on a way of `kind`, as `role`.
pub(crate) fn offer(kind: Kind, role: Role) -> u64 {
    let base = match kind {
        Kind::Chosen => 5,
        Kind::Main => 10,
        Kind::Backup(step) => 20 + step,
        Kind::Host(step) => 40 + step,
    };
    match role {
        Role::Carrier => base,
        Role::Spare => SPARE + base,
    }
}

/// The step for a way that sorts at `place` among the ways of its kind,
/// past any step in `taken` (those of the other live ways of its kind).
pub(crate) fn step(place: usize, taken: &[u64]) -> u64 {
    let mut step = place as u64;
    while taken.contains(&step) {
        step += 1;
    }
    step
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every way a join can hold, in the order our media prefers them.
    fn every_way() -> Vec<Kind> {
        let mut ways = vec![Kind::Chosen, Kind::Main];
        ways.extend((0..crate::net::backup::BACKUPS_KEPT as u64 * 2).map(Kind::Backup));
        ways.extend((0..crate::recent::HOSTS_KEPT as u64 * 2).map(Kind::Host));
        ways
    }

    #[test]
    fn the_order_of_ways_in_is_kept_by_links_and_by_offers() {
        let ways = every_way();
        for pair in ways.windows(2) {
            assert!(link(pair[0]) < link(pair[1]), "{pair:?}");
            assert!(offer(pair[0], Role::Carrier) < offer(pair[1], Role::Carrier), "{pair:?}");
            assert!(offer(pair[0], Role::Spare) < offer(pair[1], Role::Spare), "{pair:?}");
        }
    }

    #[test]
    fn no_two_ways_are_priced_alike_and_no_link_is_free() {
        let ways = every_way();
        let mut links: Vec<u64> = ways.iter().map(|&kind| link(kind)).collect();
        assert!(links.iter().all(|&price| price >= 1), "moq-lite-07 refuses a free link");
        links.dedup();
        assert_eq!(links.len(), ways.len());
        let mut offers: Vec<u64> = ways.iter().flat_map(|&kind| [offer(kind, Role::Carrier), offer(kind, Role::Spare)]).collect();
        offers.sort();
        offers.dedup();
        assert_eq!(offers.len(), ways.len() * 2);
    }

    /// The dearest real route to us is our carrier read through two hosts
    /// (in and out of each), from the dearest way; the cheapest spare is
    /// still dearer than that by far.
    #[test]
    fn the_spare_never_beats_a_route_to_the_carrier() {
        let ways = every_way();
        let dearest_host = ways.iter().map(|&kind| link(kind)).max().unwrap();
        let dearest_carrier = ways.iter().map(|&kind| offer(kind, Role::Carrier)).max().unwrap();
        let dearest_route = dearest_carrier + 4 * dearest_host;
        let cheapest_spare = ways.iter().map(|&kind| offer(kind, Role::Spare)).min().unwrap();
        assert!(cheapest_spare > dearest_route * 10, "{cheapest_spare} against {dearest_route}");
    }

    /// A moved call's host, at someone who follows the move: what it bridges
    /// to the relay arrives there dearer than straight from it, for our
    /// media carried on it and for its own camera; and it is dearer than the
    /// relay at someone who does not follow the move.
    #[test]
    fn a_moved_calls_host_wins_at_whoever_follows_the_move_and_nowhere_else() {
        let carried = offer(Kind::Chosen, Role::Carrier) + link(Kind::Chosen);
        let straight = carried + link(Kind::Chosen);
        let bridged = carried + link(Kind::Main) + link(Kind::Main);
        assert!(straight < bridged);
        let own_straight = link(Kind::Chosen);
        let own_bridged = link(Kind::Main) + link(Kind::Main);
        assert!(own_straight < own_bridged);
        // Someone who does not follow it dials it as any host.
        assert!(link(Kind::Main) + link(Kind::Main) < link(Kind::Host(0)));
    }

    /// A host bridging two relays carries a member on one to a viewer on
    /// the other, rather than the member's own spare there.
    #[test]
    fn a_bridging_host_beats_our_spare_on_the_far_relay() {
        let carried = offer(Kind::Main, Role::Carrier) + link(Kind::Main);
        let bridged = carried + link(Kind::Main) + link(Kind::Backup(0)) + link(Kind::Backup(0));
        let spare = offer(Kind::Backup(0), Role::Spare) + link(Kind::Backup(0)) + link(Kind::Backup(0));
        assert!(bridged < spare);
    }

    #[test]
    fn a_way_added_later_takes_the_next_free_step() {
        assert_eq!(step(0, &[]), 0);
        assert_eq!(step(2, &[0, 1]), 2);
        assert_eq!(step(0, &[0]), 1);
        assert_eq!(step(0, &[0, 1, 3]), 2);
    }
}

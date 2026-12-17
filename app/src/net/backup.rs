//! A room's backup relays: other relays the room can meet on when its main
//! one is down.
//!
//! **A room keeps the identity of its main relay.** A backup does not make a
//! second room: the room is still named by its main relay's link
//! (`recent::identity`), and a backup is an extra place it can meet, kept
//! with the room the way its hosts are. Each is a full link of its own, with
//! its own token, because two relays sign their tokens with separate keys.
//!
//! **Where they come from**: an invite (as `host=` values that are links,
//! which tells them from a host's `<id>.<door>`), and later the room's
//! presence. Builds from v0.5.0 read every `host=` value as a host and drop
//! one that is not an id and a door, so an invite carrying backups still
//! works there, without them (pinned in `recent.rs`'s tests).
//!
//! **What is kept is cleaned first** ([`clean`]): an http, https or iroh link
//! with no user, no fragment, and no query but its token, so nothing else a
//! sender put in a link (a door, someone's hosts) rides along with it. A link
//! is a secret like the main one: never shown, never logged, which is why
//! [`Backup`]'s `Debug` is written by hand and a backup is named by its
//! [`tag`] wherever it has to be named.
//!
//! **One per relay, the newest heard winning** ([`heard`]): a relay is its
//! identity, so a fresh token for one replaces the old. At most
//! [`BACKUPS_KEPT`], the most recently heard; forgotten after [`EXPIRES`]
//! unheard. **One removed here stays removed** ([`Dropped`]): its identity is
//! kept, no token with it, and the same relay announced again is ignored. An
//! invite is someone's deliberate choice and brings it back.
//!
//! Pure: links in, links and verdicts out.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

/// How many backup relays a room keeps. A backup is dialled beside the main
/// relay for the whole call, so each costs a session (measured at tens of
/// bytes a second idle) and a share of its relay's attention.
pub const BACKUPS_KEPT: usize = 4;

/// The longest link kept, in bytes. A relay's token is a few hundred; this
/// bounds what anyone can make everyone store.
pub const LINK_MAX: usize = 2048;

/// How long a backup is kept without being heard again: a month, as a host.
pub const EXPIRES: u64 = crate::recent::HOST_EXPIRES;

/// How many removed relays are remembered as removed.
pub const DROPPED_KEPT: usize = 16;

/// A backup link as kept: cleaned, or `None` when it is not a relay link we
/// would dial. See the module doc for the rules.
pub fn clean(link: &str) -> Option<url::Url> {
    if link.len() > LINK_MAX {
        return None;
    }
    let mut url = crate::args::relay_url(link).ok()?;
    if !url.username().is_empty() || url.password().is_some() || url.fragment().is_some() {
        return None;
    }
    let host = url.host_str().filter(|host| !host.is_empty())?;
    if url.scheme() == "iroh" && !crate::net::quality::valid_id(host) {
        return None;
    }
    let token = url.query_pairs().find(|(key, _)| key == "jwt").map(|(_, value)| value.into_owned());
    url.set_query(None);
    if let Some(token) = token {
        url.query_pairs_mut().append_pair("jwt", &token);
    }
    Some(url)
}

/// What names a relay, as a room is named: scheme, host, port and path, no
/// token. Two links with one identity are one relay.
pub fn identity(url: &url::Url) -> String {
    crate::recent::identity(url)
}

/// A short name for a backup that gives nothing away: `relay:` and the first
/// eight hex characters of the SHA-256 of its identity. The same for everyone
/// who holds that relay, whatever token each has.
pub fn tag(identity: &str) -> String {
    let digest = Sha256::digest(identity.as_bytes());
    let hex: String = digest.iter().take(4).map(|byte| format!("{byte:02x}")).collect();
    format!("relay:{hex}")
}

/// Whether `text` is a [`tag`]: `relay:` and eight lowercase hex characters.
/// What `via` and `held` carry for a backup, so anything else is not one.
pub fn valid_tag(text: &str) -> bool {
    text.strip_prefix("relay:")
        .is_some_and(|hex| hex.len() == 8 && hex.bytes().all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f')))
}

/// How the log and the health lines name a backup: `backup <8 hex>`.
pub fn spoken(tag: &str) -> String {
    format!("backup {}", tag.strip_prefix("relay:").unwrap_or(tag))
}

/// One way into a room, in the order a join prefers them: the main relay,
/// then the backups by tag, then the hosts by endpoint id. Everyone works the
/// same order out from the same names without asking anyone.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Way {
    Main,
    /// A backup relay, by its [`tag`].
    Backup(String),
    /// A host, by its endpoint id.
    Host(String),
}

/// A backup relay kept with a room.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Backup {
    /// The cleaned link, token and all: what to dial.
    link: String,
    /// Whose presence told us, or `None` when it came in an invite.
    #[serde(default)]
    told_by: Option<String>,
    /// When it was last heard, in seconds since the Unix epoch.
    heard: u64,
}

/// By hand: the link carries a token.
impl std::fmt::Debug for Backup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backup")
            .field("tag", &self.tag())
            .field("told_by", &self.told_by.as_deref().map(crate::name::short))
            .field("heard", &self.heard)
            .finish()
    }
}

impl Backup {
    /// A backup for the room whose main relay is `main`, or `None` when the
    /// link does not clean, is the main relay itself, or `told_by` is not an
    /// endpoint id.
    pub fn new(link: &str, main: &url::Url, told_by: Option<&str>, heard: u64) -> Option<Self> {
        let backup = Self::checked(link, told_by, heard)?;
        (backup.identity() != identity(main)).then_some(backup)
    }

    /// The same without a main relay to compare with: for reading the file,
    /// where the room's own link is compared afterwards.
    fn checked(link: &str, told_by: Option<&str>, heard: u64) -> Option<Self> {
        let told_by = match told_by {
            Some(by) if crate::net::quality::valid_id(by) => Some(by.to_string()),
            Some(_) => return None,
            None => None,
        };
        let url = clean(link)?;
        Some(Self {
            link: url.to_string(),
            told_by,
            heard,
        })
    }

    fn url(&self) -> Option<url::Url> {
        url::Url::parse(&self.link).ok()
    }

    /// The link, for dialling and for an invite only: it carries a token.
    pub fn link(&self) -> &str {
        &self.link
    }

    pub fn identity(&self) -> String {
        self.url().map_or_else(String::new, |url| identity(&url))
    }

    pub fn tag(&self) -> String {
        tag(&self.identity())
    }

    /// When it was last heard, in seconds since the Unix epoch.
    pub fn heard_at(&self) -> u64 {
        self.heard
    }

    /// Whose presence told us of it, or `None` when it came in a link: an
    /// invite, or one added on the Topology tab.
    pub fn told_by(&self) -> Option<&str> {
        self.told_by.as_deref()
    }

    /// What the Topology tab says it is: its host, with the port where one
    /// was written, and its scheme, as the recent list shows the main relay.
    /// An iroh key is cut to its first twelve characters. Never the token,
    /// the query or the path: the path is usually the room's own name and
    /// tells two backups apart no better than the host does.
    pub fn shown(&self) -> String {
        let Some(url) = self.url() else { return String::new() };
        let host = url.host_str().unwrap_or_default();
        let host = if url.scheme() == "iroh" && host.len() > 12 { &host[..12] } else { host };
        match url.port() {
            Some(port) => format!("{host}:{port} ({})", url.scheme()),
            None => format!("{host} ({})", url.scheme()),
        }
    }
}

/// Relays removed from a room here, by identity: never a token.
pub type Dropped = Vec<String>;

/// Takes in a backup heard now, under the rules in the module doc. Returns
/// whether the list changed.
pub fn heard(backups: &mut Vec<Backup>, dropped: &mut Dropped, backup: Backup, now: u64) -> bool {
    let identity = backup.identity();
    if dropped.contains(&identity) {
        if backup.told_by.is_some() {
            return false;
        }
        dropped.retain(|gone| *gone != identity);
    }
    let before = backups.clone();
    match backups.iter_mut().find(|known| known.identity() == identity) {
        Some(known) => {
            if backup.heard >= known.heard {
                known.link = backup.link;
                if backup.told_by.is_some() {
                    known.told_by = backup.told_by;
                }
            }
            known.heard = known.heard.max(backup.heard);
        }
        None => backups.push(backup),
    }
    settle(backups, None, now);
    *backups != before
}

/// Removes the relay with this identity and remembers that it was removed.
pub fn drop_relay(backups: &mut Vec<Backup>, dropped: &mut Dropped, identity: &str) {
    backups.retain(|backup| backup.identity() != identity);
    dropped.retain(|gone| gone != identity);
    dropped.push(identity.to_string());
    let over = dropped.len().saturating_sub(DROPPED_KEPT);
    dropped.drain(..over);
}

/// Puts a list in the shape it is kept in: none expired by `now`, none that
/// is the main relay (when given), one per identity (the most recently
/// heard), most recently heard first, at most [`BACKUPS_KEPT`].
pub fn settle(backups: &mut Vec<Backup>, main: Option<&url::Url>, now: u64) {
    let main = main.map(identity);
    backups.retain(|backup| now.saturating_sub(backup.heard) < EXPIRES && Some(backup.identity()) != main);
    backups.sort_by_key(|backup| std::cmp::Reverse(backup.heard));
    let mut seen = std::collections::HashSet::new();
    backups.retain(|backup| seen.insert(backup.identity()));
    backups.truncate(BACKUPS_KEPT);
}

/// A room's backups read from the file one by one: an entry that does not
/// read, or whose link does not clean, costs only itself. Expiry, the main
/// relay and the cap are applied once the room is read ([`settle`]).
pub fn lenient_backups<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Vec<Backup>, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    let serde_json::Value::Array(entries) = value else { return Ok(Vec::new()) };
    Ok(entries
        .into_iter()
        .filter_map(|entry| serde_json::from_value::<Backup>(entry).ok())
        .filter_map(|backup| Backup::checked(&backup.link, backup.told_by.as_deref(), backup.heard))
        .collect())
}

/// The relays removed from a room, read leniently: anything that is not an
/// identity (a relay link with no query) costs only itself.
pub fn lenient_dropped<'de, D: serde::Deserializer<'de>>(deserializer: D) -> Result<Dropped, D::Error> {
    let value = <serde_json::Value as serde::Deserialize>::deserialize(deserializer)?;
    let serde_json::Value::Array(entries) = value else { return Ok(Vec::new()) };
    let mut dropped: Dropped = entries
        .into_iter()
        .filter_map(|entry| entry.as_str().map(str::to_string))
        .filter(|text| text.len() <= LINK_MAX && clean(text).is_some_and(|url| url.query().is_none() && identity(&url) == *text))
        .collect();
    let over = dropped.len().saturating_sub(DROPPED_KEPT);
    dropped.drain(..over);
    Ok(dropped)
}

// What the Topology tab adds and removes, and what a join is handed.

/// Why a backup relay was not added or removed on the Topology tab. Each
/// says what to do in words, and none quotes what was pasted: it may hold a
/// token.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refused {
    TooLong,
    NotARelayLink,
    /// A user name, a `#` part, no host, or an iroh link whose host is not
    /// an endpoint id.
    StrayParts,
    MainRelay,
    Already,
    Full,
    /// It carries the call while the main relay is unreachable: removing it
    /// would end the call here.
    CarriesTheCall,
    /// Not in a room on a relay, so there is nothing to keep it with.
    NoRoom,
}

impl Refused {
    pub fn message(self) -> &'static str {
        match self {
            Refused::TooLong => "That link is too long (over 2048 characters).",
            Refused::NotARelayLink => "Not a relay link: paste one starting with https://, http:// or iroh://.",
            Refused::StrayParts => "This link has parts a relay link does not (a user name, or a # part), or no relay in it.",
            Refused::MainRelay => "That is the room's own relay.",
            Refused::Already => "Already a backup relay of this room.",
            Refused::Full => "A room keeps at most 4 backup relays. Remove one first.",
            Refused::CarriesTheCall => {
                "It carries the call while the relay is unreachable. Remove it once the relay is back."
            }
            Refused::NoRoom => "Join a room on a relay to add backup relays to it.",
        }
    }
}

/// Why `link` would not be added as a backup relay of the room whose
/// identity is `room`, already keeping `kept`; `None` when it would.
///
/// **It agrees with [`clean`]** on what is a link at all (a test pins it),
/// and adds what only a room can say: its own relay, one already kept, and
/// the cap. The cap is checked here because [`settle`] would otherwise push
/// the oldest out without a word. The same relay with another token is no
/// refusal: the newest link for a relay wins, as everywhere else.
pub fn refused(link: &str, room: &str, kept: &[Backup]) -> Option<Refused> {
    if link.len() > LINK_MAX {
        return Some(Refused::TooLong);
    }
    if crate::args::relay_url(link).is_err() {
        return Some(Refused::NotARelayLink);
    }
    let Some(url) = clean(link) else { return Some(Refused::StrayParts) };
    let named = identity(&url);
    if named == room {
        return Some(Refused::MainRelay);
    }
    if kept.iter().any(|backup| backup.link == url.as_str()) {
        return Some(Refused::Already);
    }
    if kept.len() >= BACKUPS_KEPT && !kept.iter().any(|backup| backup.identity() == named) {
        return Some(Refused::Full);
    }
    None
}

/// Whether a backup is used while the switch for backups announced by
/// others is `announced_on`: one from a link always, one from someone's
/// presence only with the switch on.
///
/// **The one place the switch is read**, on the interface's side only:
/// what a join is handed, what is kept from presence, and the switch's own
/// effect all ask this, and the call thread never sees the switch.
pub fn usable(told_by: Option<&str>, announced_on: bool) -> bool {
    told_by.is_none() || announced_on
}

/// The backup relays a join uses: `invited` (what this join's invite
/// listed and is not kept yet), then `kept` (what the room keeps), each
/// relay once, the invite's link winning, and only those [`usable`] with
/// the switch at `announced_on`.
pub fn in_use<'a>(invited: impl IntoIterator<Item = &'a Backup>, kept: &'a [Backup], announced_on: bool) -> Vec<Backup> {
    let mut used: Vec<Backup> = Vec::new();
    for backup in invited.into_iter().chain(kept) {
        if !usable(backup.told_by(), announced_on) {
            continue;
        }
        let named = backup.identity();
        if !used.iter().any(|known| known.identity() == named) {
            used.push(backup.clone());
        }
    }
    used
}

/// How long a kept backup goes before its session coming up counts as
/// hearing it again. Its expiry is a month, so an hour loses nothing, and
/// a session that flaps does not rewrite the rooms file each time.
pub const REFRESHED_AFTER: u64 = 60 * 60;

/// Whether the backup tagged `tag` among `backups` is due to be counted as
/// heard at `now`, its session having come up.
pub fn due(backups: &[Backup], tag: &str, now: u64) -> bool {
    backups
        .iter()
        .any(|backup| backup.tag() == tag && now.saturating_sub(backup.heard) >= REFRESHED_AFTER)
}

/// Counts the backup tagged `tag` as heard at `now`, when [`due`]: its
/// session came up, so it still works, and its month starts again. Never
/// adds one, and a removed one is not in the list to be found. Whether it
/// changed.
pub fn reached(backups: &mut [Backup], tag: &str, now: u64) -> bool {
    if !due(backups, tag, now) {
        return false;
    }
    for backup in backups.iter_mut().filter(|backup| backup.tag() == tag) {
        backup.heard = backup.heard.max(now);
    }
    true
}

/// How a join's session to one backup relay is doing, for the Topology
/// tab's list. Whether it carries our media is said apart, by where our
/// media goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reach {
    /// Dialled, not up yet.
    Dialling,
    Up,
    /// Up, but it said it is going away.
    Draining,
    /// Down, and dialled again.
    Retrying,
    /// It refused us, its token most likely; not dialled again this call.
    TurnedAway,
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOKEN: &str = "eyJhbGciOiJIUzI1NiJ9.backup-secret.signature";

    fn url(text: &str) -> url::Url {
        text.parse().unwrap()
    }

    fn main() -> url::Url {
        url("https://relay.example.com/team?jwt=main")
    }

    fn id(c: char) -> String {
        std::iter::repeat_n(c, 64).collect()
    }

    fn backup(link: &str, heard: u64) -> Backup {
        Backup::new(link, &main(), Some(&id('a')), heard).expect("a backup")
    }

    #[test]
    fn a_link_is_kept_only_as_an_http_https_or_iroh_link_with_its_token_alone() {
        let kept = |link: &str| clean(link).map(|url| url.to_string());
        assert_eq!(kept(&format!("https://b.example.com/team?jwt={TOKEN}&door=x&host=y")).unwrap(), format!("https://b.example.com/team?jwt={TOKEN}"));
        assert_eq!(kept("http://localhost:4444/team").unwrap(), "http://localhost:4444/team");
        assert_eq!(kept(&format!("iroh://{}/team?jwt=t", id('c'))).unwrap(), format!("iroh://{}/team?jwt=t", id('c')));
        for refused in [
            "moqt://b.example.com/team",
            "ftp://b.example.com/team",
            "https://user:pass@b.example.com/team",
            "https://user@b.example.com/team",
            "https://b.example.com/team#somewhere",
            "iroh://not-an-id/team",
            "not a link",
            "",
        ] {
            assert_eq!(kept(refused), None, "{refused}");
        }
        let long = format!("https://b.example.com/team?jwt={}", "x".repeat(LINK_MAX));
        assert_eq!(kept(&long), None, "past the cap");
        let head = "https://b.example.com/team?jwt=";
        let just = format!("{head}{}", "x".repeat(LINK_MAX - head.len()));
        assert_eq!(just.len(), LINK_MAX);
        assert!(kept(&just).is_some(), "at the cap");
    }

    #[test]
    fn the_main_relay_is_no_backup_whatever_its_token() {
        assert!(Backup::new("https://relay.example.com:443/team?jwt=other", &main(), None, 1).is_none());
        assert!(Backup::new("https://relay.example.com/other", &main(), None, 1).is_some(), "another room's path");
        assert!(Backup::new("https://b.example.com/team", &main(), Some("someone"), 1).is_none(), "told by no id");
    }

    #[test]
    fn a_tag_names_the_relay_not_the_token() {
        let one = backup("https://b.example.com/team?jwt=one", 1);
        let other = backup("https://b.example.com:443/team?jwt=two", 1);
        assert_eq!(one.tag(), other.tag());
        assert_ne!(one.tag(), backup("https://c.example.com/team", 1).tag());
        let named = one.tag();
        assert_eq!(named.len(), "relay:".len() + 8);
        assert!(named.starts_with("relay:") && named["relay:".len()..].bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
        // Pinned, so a change of hash or identity is a choice and not an accident:
        // everyone has to agree on it.
        assert_eq!(named, "relay:59a8c39c");
        assert_eq!(one.identity(), "https://b.example.com:443/team");
    }

    #[test]
    fn a_tag_is_relay_and_eight_lowercase_hex_and_is_spoken_without_the_word() {
        assert!(valid_tag("relay:59a8c39c"));
        assert!(valid_tag(&tag("https://b.example.com:443/team")));
        for bad in ["relay:59A8C39C", "relay:59a8c39", "relay:59a8c39c0", "relay", "59a8c39c", "relay:59a8c39g", ""] {
            assert!(!valid_tag(bad), "{bad}");
        }
        assert_eq!(spoken("relay:59a8c39c"), "backup 59a8c39c");
    }

    #[test]
    fn ways_go_main_then_backups_by_tag_then_hosts_by_id() {
        let mut ways = vec![
            Way::Host(id('1')),
            Way::Backup("relay:ffff0000".into()),
            Way::Main,
            Way::Host(id('0')),
            Way::Backup("relay:0000ffff".into()),
        ];
        ways.sort();
        assert_eq!(
            ways,
            [Way::Main, Way::Backup("relay:0000ffff".into()), Way::Backup("relay:ffff0000".into()), Way::Host(id('0')), Way::Host(id('1'))]
        );
    }

    #[test]
    fn the_newest_heard_link_for_a_relay_wins_and_an_older_one_does_not() {
        let (mut backups, mut dropped) = (Vec::new(), Dropped::new());
        assert!(heard(&mut backups, &mut dropped, backup("https://b.example.com/team?jwt=one", 10), 10));
        assert!(heard(&mut backups, &mut dropped, backup("https://b.example.com/team?jwt=two", 20), 20));
        assert_eq!(backups.len(), 1);
        assert!(backups[0].link().ends_with("jwt=two"));
        assert!(!heard(&mut backups, &mut dropped, backup("https://b.example.com/team?jwt=old", 15), 20), "older than what is kept");
        assert!(backups[0].link().ends_with("jwt=two"));
        assert!(!heard(&mut backups, &mut dropped, backup("https://b.example.com/team?jwt=two", 20), 20), "the same again");
    }

    #[test]
    fn four_are_kept_the_most_recently_heard_and_a_month_unheard_is_forgotten() {
        let (mut backups, mut dropped) = (Vec::new(), Dropped::new());
        for n in 0..6u64 {
            heard(&mut backups, &mut dropped, backup(&format!("https://b{n}.example.com/team"), 100 + n), 100 + n);
        }
        let hosts: Vec<String> = backups.iter().map(|b| url(b.link()).host_str().unwrap().to_string()).collect();
        assert_eq!(hosts, ["b5.example.com", "b4.example.com", "b3.example.com", "b2.example.com"]);
        settle(&mut backups, None, 103 + EXPIRES);
        assert_eq!(backups.len(), 2, "b3 and older expired");
    }

    #[test]
    fn a_relay_removed_here_stays_removed_when_announced_but_an_invite_brings_it_back() {
        let (mut backups, mut dropped) = (Vec::new(), Dropped::new());
        heard(&mut backups, &mut dropped, backup("https://b.example.com/team?jwt=one", 1), 1);
        let identity = backups[0].identity();
        drop_relay(&mut backups, &mut dropped, &identity);
        assert!(backups.is_empty());
        assert_eq!(dropped, std::slice::from_ref(&identity));
        assert!(!dropped[0].contains("jwt"), "no token is kept for a removed relay");
        assert!(!heard(&mut backups, &mut dropped, backup("https://b.example.com/team?jwt=fresh", 5), 5), "announced again");
        assert!(backups.is_empty());
        let invited = Backup::new("https://b.example.com/team?jwt=fresh", &main(), None, 6).unwrap();
        assert!(heard(&mut backups, &mut dropped, invited, 6));
        assert_eq!(backups.len(), 1);
        assert!(dropped.is_empty());
    }

    #[test]
    fn removed_relays_are_capped_the_oldest_forgotten() {
        let (mut backups, mut dropped) = (Vec::new(), Dropped::new());
        for n in 0..DROPPED_KEPT + 3 {
            drop_relay(&mut backups, &mut dropped, &format!("https://b{n}.example.com:443/team"));
        }
        assert_eq!(dropped.len(), DROPPED_KEPT);
        assert_eq!(dropped[0], "https://b3.example.com:443/team");
    }

    #[test]
    fn settling_drops_the_main_relay_and_duplicates() {
        let mut backups = vec![
            Backup::checked("https://relay.example.com/team?jwt=x", None, 5).unwrap(),
            Backup::checked("https://b.example.com/team?jwt=old", None, 4).unwrap(),
            Backup::checked("https://b.example.com/team?jwt=new", None, 6).unwrap(),
        ];
        settle(&mut backups, Some(&main()), 10);
        assert_eq!(backups.len(), 1);
        assert!(backups[0].link().ends_with("jwt=new"));
    }

    #[test]
    fn a_backup_never_shows_its_link() {
        let backup = backup(&format!("https://b.example.com/team?jwt={TOKEN}"), 1);
        let shown = format!("{backup:?} {:?}", vec![backup.clone()]);
        assert!(!shown.contains(TOKEN) && !shown.contains("backup-secret") && !shown.contains("b.example.com"), "{shown}");
        assert!(shown.contains(&backup.tag()));
    }

    #[test]
    fn a_link_is_refused_in_words_exactly_when_it_does_not_clean() {
        let room = identity(&main());
        let long = format!("https://b.example.com/team?jwt={}", "x".repeat(LINK_MAX));
        let table: [(&str, Option<Refused>); 13] = [
            ("https://b.example.com/team?jwt=t", None),
            ("http://localhost:4444/team", None),
            ("https://b.example.com/team?jwt=t&door=x", None),
            (long.as_str(), Some(Refused::TooLong)),
            ("ftp://b.example.com/team", Some(Refused::NotARelayLink)),
            ("moqt://b.example.com/team", Some(Refused::NotARelayLink)),
            ("not a link", Some(Refused::NotARelayLink)),
            ("", Some(Refused::NotARelayLink)),
            ("https://user@b.example.com/team", Some(Refused::StrayParts)),
            ("https://user:pass@b.example.com/team", Some(Refused::StrayParts)),
            ("https://b.example.com/team#here", Some(Refused::StrayParts)),
            ("iroh://not-an-id/team", Some(Refused::StrayParts)),
            ("iroh:///team", Some(Refused::StrayParts)),
        ];
        for (link, expected) in &table {
            assert_eq!(refused(link, &room, &[]), *expected, "{link}");
            assert_eq!(refused(link, &room, &[]).is_none(), clean(link).is_some(), "{link}: refused and clean disagree");
        }
        let id_link = format!("iroh://{}/team", id('c'));
        assert_eq!(refused(&id_link, &room, &[]), None);
    }

    #[test]
    fn the_room_says_its_own_relay_one_kept_and_the_cap() {
        let room = identity(&main());
        assert_eq!(refused("https://relay.example.com:443/team?jwt=other", &room, &[]), Some(Refused::MainRelay));
        let kept: Vec<Backup> = (0..BACKUPS_KEPT).map(|n| Backup::new(&format!("https://b{n}.example.com/team?jwt=t"), &main(), None, 1).unwrap()).collect();
        assert_eq!(refused("https://b0.example.com/team?jwt=t", &room, &kept), Some(Refused::Already));
        assert_eq!(refused("https://b0.example.com/team?jwt=fresh", &room, &kept), None, "a new token for one kept replaces it");
        assert_eq!(refused("https://b9.example.com/team", &room, &kept), Some(Refused::Full));
        assert_eq!(refused("https://b9.example.com/team", &room, &kept[..3]), None);
    }

    #[test]
    fn no_refusal_quotes_anything() {
        for refusal in [
            Refused::TooLong,
            Refused::NotARelayLink,
            Refused::StrayParts,
            Refused::MainRelay,
            Refused::Already,
            Refused::Full,
            Refused::CarriesTheCall,
            Refused::NoRoom,
        ] {
            let said = refusal.message();
            assert!(!said.is_empty() && !said.contains("jwt") && !said.contains("{"), "{said}");
        }
    }

    #[test]
    fn a_backup_is_shown_by_host_and_scheme_never_its_token_path_or_query() {
        let shown = backup(&format!("https://b.example.com:4444/secret-room?jwt={TOKEN}"), 1).shown();
        assert_eq!(shown, "b.example.com:4444 (https)");
        assert_eq!(backup("https://b.example.com/team", 1).shown(), "b.example.com (https)");
        let iroh = backup(&format!("iroh://{}/team?jwt={TOKEN}", id('c')), 1).shown();
        assert_eq!(iroh, format!("{} (iroh)", &id('c')[..12]));
        for shown in [shown, iroh] {
            assert!(!shown.contains(TOKEN) && !shown.contains("jwt") && !shown.contains("room") && !shown.contains('?'), "{shown}");
        }
        assert_eq!(Backup::new("https://b.example.com/team", &main(), None, 1).unwrap().told_by(), None);
        assert_eq!(backup("https://b.example.com/team", 1).told_by(), Some(id('a').as_str()));
    }

    #[test]
    fn announced_backups_are_used_only_with_the_switch_on_and_linked_ones_always() {
        assert!(usable(None, true) && usable(None, false));
        assert!(usable(Some("someone"), true));
        assert!(!usable(Some("someone"), false));
        let linked = Backup::new("https://b.example.com/team?jwt=invite", &main(), None, 5).unwrap();
        let kept = vec![
            Backup::new("https://b.example.com/team?jwt=kept", &main(), None, 4).unwrap(),
            backup("https://c.example.com/team", 3),
            Backup::new("https://d.example.com/team", &main(), None, 2).unwrap(),
        ];
        let links = |used: Vec<Backup>| used.iter().map(|backup| backup.link().to_string()).collect::<Vec<_>>();
        assert_eq!(
            links(in_use([&linked], &kept, true)),
            ["https://b.example.com/team?jwt=invite", "https://c.example.com/team", "https://d.example.com/team"],
            "the invite's link wins, each relay once"
        );
        assert_eq!(links(in_use([&linked], &kept, false)), ["https://b.example.com/team?jwt=invite", "https://d.example.com/team"]);
        assert!(in_use([], &[], true).is_empty());
    }

    #[test]
    fn a_session_coming_up_refreshes_a_kept_backup_at_most_hourly_and_adds_none() {
        let mut backups = vec![backup("https://b.example.com/team", 100)];
        let tag = backups[0].tag();
        assert!(!reached(&mut backups, &tag, 100 + REFRESHED_AFTER - 1), "too soon");
        assert_eq!(backups[0].heard_at(), 100);
        assert!(due(&backups, &tag, 100 + REFRESHED_AFTER));
        assert!(reached(&mut backups, &tag, 100 + REFRESHED_AFTER));
        assert_eq!(backups[0].heard_at(), 100 + REFRESHED_AFTER);
        assert!(!reached(&mut backups, "relay:00000000", 100 * REFRESHED_AFTER), "an unknown tag");
        assert_eq!(backups.len(), 1);
    }

    #[test]
    fn the_file_is_read_leniently() {
        #[derive(Deserialize)]
        struct Room {
            #[serde(default, deserialize_with = "lenient_backups")]
            backups: Vec<Backup>,
            #[serde(default, deserialize_with = "lenient_dropped")]
            dropped_backups: Dropped,
        }
        let text = format!(
            r#"{{"backups":[{{"link":"https://b.example.com/team?jwt=t&door=d","heard":3}},
                {{"link":"ftp://x/y","heard":1}},{{"link":"https://c.example.com/team"}},7,
                {{"link":"https://d.example.com/team","told_by":"nobody","heard":1}},
                {{"link":"https://e.example.com/team","told_by":"{}","heard":2}}],
              "dropped_backups":["https://f.example.com:443/team","https://g.example.com/team?jwt=x",3,"rubbish"]}}"#,
            id('a')
        );
        let room: Room = serde_json::from_str(&text).unwrap();
        let links: Vec<&str> = room.backups.iter().map(Backup::link).collect();
        assert_eq!(links, ["https://b.example.com/team?jwt=t", "https://e.example.com/team"]);
        assert_eq!(room.dropped_backups, ["https://f.example.com:443/team"]);
        let wrong: Room = serde_json::from_str(r#"{"backups":"x","dropped_backups":{}}"#).unwrap();
        assert!(wrong.backups.is_empty() && wrong.dropped_backups.is_empty());
    }
}

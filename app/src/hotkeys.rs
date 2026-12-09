//! Keyboard shortcuts: what each action is, which key does it, and the user's
//! changes to that.
//!
//! **One table, no UI in it.** The page's key handler turns a keyboard event
//! into a [`Chord`] and asks the [`Keymap`] what it means; the settings tab
//! reads and edits the same map. Kept free of Dioxus so a system-wide key
//! source could feed the same table later, and so the rules here are tested
//! without a window.
//!
//! **Chords are written as text people can edit**: lowercase, modifiers then
//! the key, joined by `+` -- `m`, `cmd+shift+l`, `ctrl+,`, `f5`, `space`. That
//! is the form `settings.json` stores and the log prints.
//!
//! Esc is not here: it closes things, everywhere, and cannot be rebound.

use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

/// Where an action is listed in the settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Section {
    InACall,
    Subrooms,
    App,
}

impl Section {
    /// Every section, in the order the settings list them.
    pub const ALL: [Section; 3] = [Section::InACall, Section::Subrooms, Section::App];

    /// The heading, as written; the settings show it in capitals.
    pub fn title(self) -> &'static str {
        match self {
            Section::InACall => "In a call",
            Section::Subrooms => "Subrooms",
            Section::App => "App",
        }
    }
}

/// Something a key can do.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Action {
    ToggleMic,
    ToggleCamera,
    ShareScreen,
    /// Only the people in our room, edge to edge, and back.
    CompactView,
    Leave,
    MainRoom,
    NewSubroom,
    /// One action on nine keys: a modifier, chosen by the person, with each of
    /// the digits 1 to 9, which stay fixed. See [`Binding::Digits`].
    JoinSubroom,
    /// Only while a person's menu is open, on that person.
    TileJoin,
    /// Only while a person's menu is open, on that person.
    TileInvite,
    OpenSettings,
}

impl Action {
    /// Every action, in the order the settings list them. A lookup that finds
    /// two actions on one chord (only possible in a hand-edited file) takes
    /// the first.
    pub const ALL: [Action; 11] = [
        Action::ToggleMic,
        Action::ToggleCamera,
        Action::ShareScreen,
        Action::CompactView,
        Action::Leave,
        Action::MainRoom,
        Action::NewSubroom,
        Action::JoinSubroom,
        Action::TileJoin,
        Action::TileInvite,
        Action::OpenSettings,
    ];

    /// The name `settings.json` stores it under. Never change one: a renamed
    /// id silently drops everyone's binding for it.
    pub fn id(self) -> &'static str {
        match self {
            Action::ToggleMic => "toggle_mic",
            Action::ToggleCamera => "toggle_camera",
            Action::ShareScreen => "share_screen",
            Action::CompactView => "compact_view",
            Action::Leave => "leave",
            Action::MainRoom => "main_room",
            Action::NewSubroom => "new_subroom",
            Action::JoinSubroom => "join_subroom",
            Action::TileJoin => "tile_join",
            Action::TileInvite => "tile_invite",
            Action::OpenSettings => "open_settings",
        }
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|action| action.id() == id)
    }

    pub fn title(self) -> &'static str {
        match self {
            Action::ToggleMic => "Toggle microphone",
            Action::ToggleCamera => "Toggle camera",
            Action::ShareScreen => "Share screen",
            Action::CompactView => "Compact view",
            Action::Leave => "Leave call",
            Action::MainRoom => "Go to the main room",
            Action::NewSubroom => "New subroom, alone",
            Action::JoinSubroom => "Join subroom 1\u{2013}9",
            Action::TileJoin => "Join their subroom",
            Action::TileInvite => "Invite them to my room",
            Action::OpenSettings => "Open settings",
        }
    }

    pub fn description(self) -> &'static str {
        match self {
            Action::ToggleMic => "Mute or unmute, as the microphone button does",
            Action::ToggleCamera => "Turn the camera off or on",
            Action::ShareScreen => "Stop sharing, or open the list of screens to share",
            Action::CompactView => "Show only the people in your room, edge to edge; again to go back",
            Action::Leave => "Leave the call, or cancel one still connecting",
            Action::MainRoom => "Leave your subroom for the main room",
            Action::NewSubroom => "Go to a new subroom with nobody else in it",
            Action::JoinSubroom => {
                "The open subrooms by number, in the subroom menu's order. Choose the modifier; the digits stay"
            }
            Action::TileJoin => "In a person's menu: go to their subroom",
            Action::TileInvite => "In a person's menu: ask them to your subroom or the main room",
            Action::OpenSettings => "Show this window",
        }
    }

    pub fn section(self) -> Section {
        match self {
            Action::OpenSettings => Section::App,
            Action::MainRoom | Action::NewSubroom | Action::JoinSubroom | Action::TileJoin | Action::TileInvite => {
                Section::Subrooms
            }
            _ => Section::InACall,
        }
    }

    /// The key it has until someone changes it. `cmd` on macOS, `ctrl`
    /// elsewhere, as each platform's other apps do.
    ///
    /// **Cmd+0 (Ctrl+0) also resets the page zoom**: blitz-shell acts on it
    /// before handing the key on to us, and there is no way to stop it.
    /// Accepted for the main room: zoom is reset only if someone zoomed, and
    /// going back to the main room is the more useful of the two.
    pub fn default_binding(self) -> Binding {
        let action = Mods::PLATFORM;
        let chord = match self {
            Action::ToggleMic => Chord::plain(Key::Char('m')),
            Action::ToggleCamera => Chord::plain(Key::Char('v')),
            Action::ShareScreen => Chord::plain(Key::Char('s')),
            Action::CompactView => Chord::plain(Key::Char('c')),
            Action::Leave => Chord::new(action.with(Mods::SHIFT), Key::Char('l')),
            Action::MainRoom => Chord::new(action, Key::Char('0')),
            Action::NewSubroom => Chord::new(action, Key::Char('n')),
            Action::JoinSubroom => return Binding::Digits(action),
            Action::TileJoin => Chord::plain(Key::Char('j')),
            Action::TileInvite => Chord::plain(Key::Char('i')),
            Action::OpenSettings => Chord::new(action, Key::Char(',')),
        };
        Binding::Chord(chord)
    }

    /// Whether its binding is a modifier for the digits rather than a chord.
    pub fn is_digits(self) -> bool {
        self == Action::JoinSubroom
    }
}

/// The highest digit [`Binding::Digits`] covers: the keys 1 to 9.
pub const DIGITS: u8 = 9;

/// What an action is bound to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Binding {
    Chord(Chord),
    /// The modifier held with each digit from 1 to [`DIGITS`]: nine chords,
    /// one per subroom number. Never with Shift, which changes what a digit
    /// types on most layouts (Shift+1 is `!`).
    Digits(Mods),
}

impl Binding {
    /// Every chord it takes.
    pub fn chords(self) -> Vec<Chord> {
        match self {
            Binding::Chord(chord) => vec![chord],
            Binding::Digits(mods) => (1..=DIGITS).map(|n| Chord::new(mods, digit_key(n))).collect(),
        }
    }

    /// The chord for subroom `n`, or the chord itself.
    pub fn digit(self, n: u8) -> Option<Chord> {
        match self {
            Binding::Digits(mods) if (1..=DIGITS).contains(&n) => Some(Chord::new(mods, digit_key(n))),
            _ => None,
        }
    }

    /// The keys to press, one per key cap; the digits as one cap, `1–9`.
    pub fn caps(self, mac: bool) -> Vec<String> {
        match self {
            Binding::Chord(chord) => chord.caps(mac),
            Binding::Digits(mods) => {
                let mut caps = Chord::new(mods, digit_key(1)).caps(mac);
                caps.pop();
                caps.push(format!("1\u{2013}{DIGITS}"));
                caps
            }
        }
    }
}

impl fmt::Display for Binding {
    /// As `settings.json` stores it: a chord, or the family's modifiers
    /// with `digit` for the key, `cmd+digit`, or `digit` with none.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Binding::Chord(chord) => write!(f, "{chord}"),
            Binding::Digits(mods) => {
                write_mods(f, *mods)?;
                f.write_str("digit")
            }
        }
    }
}

/// The key for digit `n`, 0 to 9.
fn digit_key(n: u8) -> Key {
    Key::Char(char::from(b'0' + n.min(9)))
}

/// The digit 1 to [`DIGITS`] a key is, if it is one.
pub fn digit_of(key: Key) -> Option<u8> {
    match key {
        Key::Char(c) => c.to_digit(10).map(|n| n as u8).filter(|n| (1..=DIGITS).contains(n)),
        _ => None,
    }
}

/// Which modifiers are held. `cmd` is the Command key on macOS and the
/// Super/Windows key elsewhere.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Mods {
    pub cmd: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub shift: bool,
}

impl Mods {
    pub const NONE: Mods = Mods { cmd: false, ctrl: false, alt: false, shift: false };
    pub const CMD: Mods = Mods { cmd: true, ..Mods::NONE };
    pub const CTRL: Mods = Mods { ctrl: true, ..Mods::NONE };
    pub const SHIFT: Mods = Mods { shift: true, ..Mods::NONE };
    /// The modifier a platform's own shortcuts use: Command on macOS, Ctrl
    /// elsewhere.
    pub const PLATFORM: Mods = if cfg!(target_os = "macos") { Mods::CMD } else { Mods::CTRL };

    pub const fn with(self, other: Mods) -> Mods {
        Mods {
            cmd: self.cmd || other.cmd,
            ctrl: self.ctrl || other.ctrl,
            alt: self.alt || other.alt,
            shift: self.shift || other.shift,
        }
    }
}

/// A key that is not a modifier.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Key {
    /// A printable character, lowercase where it has a case.
    Char(char),
    Named(Named),
    /// A function key, `f1` to `f24`.
    F(u8),
}

/// The named keys a chord can use.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Named {
    Space,
    Enter,
    Tab,
    Backspace,
    Delete,
    Escape,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
}

impl Named {
    const ALL: [Named; 15] = [
        Named::Space,
        Named::Enter,
        Named::Tab,
        Named::Backspace,
        Named::Delete,
        Named::Escape,
        Named::Up,
        Named::Down,
        Named::Left,
        Named::Right,
        Named::Home,
        Named::End,
        Named::PageUp,
        Named::PageDown,
        Named::Insert,
    ];

    /// How it is written in a chord.
    pub fn name(self) -> &'static str {
        match self {
            Named::Space => "space",
            Named::Enter => "enter",
            Named::Tab => "tab",
            Named::Backspace => "backspace",
            Named::Delete => "delete",
            Named::Escape => "esc",
            Named::Up => "up",
            Named::Down => "down",
            Named::Left => "left",
            Named::Right => "right",
            Named::Home => "home",
            Named::End => "end",
            Named::PageUp => "pageup",
            Named::PageDown => "pagedown",
            Named::Insert => "insert",
        }
    }

    /// How a key cap shows it.
    fn label(self) -> &'static str {
        match self {
            Named::Space => "Space",
            Named::Enter => "Enter",
            Named::Tab => "Tab",
            Named::Backspace => "Backspace",
            Named::Delete => "Delete",
            Named::Escape => "Esc",
            Named::Up => "\u{2191}",
            Named::Down => "\u{2193}",
            Named::Left => "\u{2190}",
            Named::Right => "\u{2192}",
            Named::Home => "Home",
            Named::End => "End",
            Named::PageUp => "PgUp",
            Named::PageDown => "PgDn",
            Named::Insert => "Insert",
        }
    }

    fn parse(text: &str) -> Option<Named> {
        let alias = match text {
            "escape" => Some(Named::Escape),
            "return" => Some(Named::Enter),
            "del" => Some(Named::Delete),
            _ => None,
        };
        alias.or_else(|| Named::ALL.into_iter().find(|named| named.name() == text))
    }
}

impl Key {
    /// A typed character as a key: lowercased, so `L` and `l` are one key and
    /// Shift is the modifier's business. Whitespace has its own names.
    pub fn from_char(c: char) -> Option<Key> {
        match c {
            ' ' => Some(Key::Named(Named::Space)),
            '\n' | '\r' => Some(Key::Named(Named::Enter)),
            '\t' => Some(Key::Named(Named::Tab)),
            c if c.is_control() || c.is_whitespace() => None,
            c => Some(Key::Char(c.to_lowercase().next().unwrap_or(c))),
        }
    }
}

impl fmt::Display for Key {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // `+` is the separator, so it goes by a name.
            Key::Char('+') => f.write_str("plus"),
            Key::Char(c) => write!(f, "{c}"),
            Key::Named(named) => f.write_str(named.name()),
            Key::F(n) => write!(f, "f{n}"),
        }
    }
}

impl FromStr for Key {
    type Err = ChordError;

    fn from_str(text: &str) -> Result<Key, ChordError> {
        if text == "plus" {
            return Ok(Key::Char('+'));
        }
        if let Some(named) = Named::parse(text) {
            return Ok(Key::Named(named));
        }
        if let Some(n) = text.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()) {
            if (1..=24).contains(&n) {
                return Ok(Key::F(n));
            }
        }
        let mut chars = text.chars();
        match (chars.next(), chars.next()) {
            (Some(c), None) => Key::from_char(c).ok_or_else(|| ChordError::UnknownKey(text.to_string())),
            _ => Err(ChordError::UnknownKey(text.to_string())),
        }
    }
}

/// Which key a press of a printable key is, from the character it produced
/// and the key at that position on a US layout (`physical`, for a letter or
/// digit).
///
/// - **With Alt held, by position**: on macOS Option composes another
///   character (Option+L is `¬`).
/// - **A top-row digit with Cmd or Ctrl held, by position**, so the subroom
///   digits work where the unshifted top row is not digits (AZERTY's `&é"'`).
///   Not with Shift: Shift with a digit goes by its character (`!`), as it
///   always has, so a binding saved that way still matches. On a layout with
///   digits on the top row the character is that digit anyway.
/// - Otherwise by the character.
pub fn read_key(mods: Mods, character: Option<Key>, physical: Option<Key>) -> Option<Key> {
    let digit = physical.filter(|key| matches!(key, Key::Char(c) if c.is_ascii_digit()));
    if mods.alt {
        physical.or(character)
    } else if (mods.cmd || mods.ctrl) && !mods.shift && digit.is_some() {
        digit
    } else {
        character
    }
}

/// A key with the modifiers held for it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Chord {
    pub mods: Mods,
    pub key: Key,
}

/// Why a chord's text did not parse.
#[derive(Clone, Debug, PartialEq)]
pub enum ChordError {
    Empty,
    UnknownKey(String),
    UnknownModifier(String),
}

impl fmt::Display for ChordError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ChordError::Empty => f.write_str("no key"),
            ChordError::UnknownKey(key) => write!(f, "unknown key {key:?}"),
            ChordError::UnknownModifier(name) => write!(f, "unknown modifier {name:?}"),
        }
    }
}

impl Chord {
    pub const fn new(mods: Mods, key: Key) -> Chord {
        Chord { mods, key }
    }

    pub const fn plain(key: Key) -> Chord {
        Chord::new(Mods::NONE, key)
    }

    /// A chord as a keyboard reports it: the key it produced, and what was
    /// held. Shift is dropped for a character that has no case, because the
    /// character already carries it -- Shift+/ arrives as `?`, and is stored
    /// as `?`, not `shift+?`, so that the binding and the press agree.
    pub fn pressed(mods: Mods, key: Key) -> Chord {
        let mods = match key {
            Key::Char(c) if !c.is_alphabetic() => Mods { shift: false, ..mods },
            _ => mods,
        };
        Chord::new(mods, key)
    }

    /// Whether this is Esc with nothing held: it closes things and is never
    /// a binding.
    pub fn is_escape(&self) -> bool {
        self.key == Key::Named(Named::Escape) && self.mods == Mods::NONE
    }

    /// The keys to press, one per key cap: `⌃ ⌥ ⇧ ⌘ L` on macOS, in Apple's
    /// order, and `Ctrl Alt Shift Super L` elsewhere.
    pub fn caps(&self, mac: bool) -> Vec<String> {
        let Mods { cmd, ctrl, alt, shift } = self.mods;
        let names = if mac {
            [(ctrl, "\u{2303}"), (alt, "\u{2325}"), (shift, "\u{21E7}"), (cmd, "\u{2318}")]
        } else {
            [(ctrl, "Ctrl"), (alt, "Alt"), (shift, "Shift"), (cmd, "Super")]
        };
        let mut caps: Vec<String> = names
            .into_iter()
            .filter(|(held, _)| *held)
            .map(|(_, name)| name.to_string())
            .collect();
        caps.push(match self.key {
            Key::Char(c) => c.to_uppercase().collect(),
            Key::Named(named) => named.label().to_string(),
            Key::F(n) => format!("F{n}"),
        });
        caps
    }

    /// The chord in one piece, for running text: `⇧⌘L` on macOS,
    /// `Ctrl+Shift+L` elsewhere.
    pub fn label(&self, mac: bool) -> String {
        self.caps(mac).join(if mac { "" } else { "+" })
    }

    /// [`label`](Self::label) for the platform this is built for: the hint
    /// beside a menu item.
    pub fn hint(&self) -> String {
        self.label(cfg!(target_os = "macos"))
    }
}

/// The modifiers as a chord's text starts: `cmd+shift+`.
fn write_mods(f: &mut fmt::Formatter<'_>, mods: Mods) -> fmt::Result {
    let Mods { cmd, ctrl, alt, shift } = mods;
    for (held, name) in [(cmd, "cmd"), (ctrl, "ctrl"), (alt, "alt"), (shift, "shift")] {
        if held {
            write!(f, "{name}+")?;
        }
    }
    Ok(())
}

impl fmt::Display for Chord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write_mods(f, self.mods)?;
        write!(f, "{}", self.key)
    }
}

/// The text of a chord, squeezed and lowercased, split into its modifiers and
/// the key's text: lenient about case, spaces and modifier spellings.
fn split_chord(text: &str) -> Result<(Mods, String), ChordError> {
    let text: String = text.trim().to_lowercase().chars().filter(|c| !c.is_whitespace()).collect();
    if text.is_empty() {
        return Err(ChordError::Empty);
    }
    let mut parts: Vec<&str> = text.split('+').collect();
    // `ctrl++`: the key was a plus, split into two empty pieces.
    if text.ends_with("++") {
        parts.truncate(parts.len() - 2);
        parts.push("plus");
    }
    let Some(key) = parts.pop() else { return Err(ChordError::Empty) };
    if key.is_empty() {
        return Err(ChordError::Empty);
    }
    let mut mods = Mods::NONE;
    for part in parts {
        match part {
            "cmd" | "command" | "super" | "meta" | "win" => mods.cmd = true,
            "ctrl" | "control" => mods.ctrl = true,
            "alt" | "option" | "opt" => mods.alt = true,
            "shift" => mods.shift = true,
            other => return Err(ChordError::UnknownModifier(other.to_string())),
        }
    }
    Ok((mods, key.to_string()))
}

impl FromStr for Chord {
    type Err = ChordError;

    /// Lenient about case, spaces and modifier spellings (`command`, `super`,
    /// `meta`, `control`, `option`), strict about everything else.
    fn from_str(text: &str) -> Result<Chord, ChordError> {
        let (mods, key) = split_chord(text)?;
        Ok(Chord::new(mods, key.parse()?))
    }
}

/// Why a binding was refused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Refusal {
    /// Another action has it.
    Taken(Action),
    /// Esc, which closes things everywhere and cannot be bound.
    Reserved,
    /// The subroom digits were given a key that is not a digit from 1 to 9.
    NotADigit,
    /// The subroom digits were given Shift, which turns a digit into another
    /// character on most layouts, so the key would never arrive as a digit.
    Shifted,
}

/// Reads the subroom digits' saved text: `cmd+digit`, `digit` with no
/// modifier. Shift is refused, as [`Keymap::set_binding`] refuses it.
fn parse_digits(text: &str) -> Result<Mods, String> {
    let (mods, key) = split_chord(text).map_err(|error| error.to_string())?;
    if key != "digit" {
        return Err(format!("the key must be \"digit\", not {key:?}"));
    }
    if mods.shift {
        return Err("shift cannot be held with the digits".to_string());
    }
    Ok(mods)
}

/// Every action's key: the defaults, with the user's changes over them.
///
/// Only changes are kept, so a default that changes in a later version
/// reaches everyone who never touched it. `None` in the overrides is a key
/// the user removed on purpose.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Keymap {
    overrides: BTreeMap<Action, Option<Binding>>,
    /// Entries for actions this build does not know, a newer build's, kept as
    /// they were and written back, so saving here does not drop them.
    unknown: BTreeMap<String, String>,
}

impl Keymap {
    /// The map from `settings.json`'s `hotkeys`: action id to chord text, an
    /// empty string meaning unbound. The subroom digits are stored as their
    /// modifier with `digit` for the key: `cmd+digit`.
    ///
    /// **Nothing in the file can break the app.** A chord that does not parse
    /// is skipped with a log line, and the action keeps its default. An
    /// unknown id (a newer build's action, a typo) is kept aside untouched. A
    /// file that gives one key to two actions loads, and the first in
    /// [`Action::ALL`] wins.
    pub fn from_overrides(saved: &BTreeMap<String, String>) -> Keymap {
        let mut keymap = Keymap::default();
        for (id, text) in saved {
            let Some(action) = Action::from_id(id) else {
                tracing::warn!("settings: keeping hotkey for unknown action {id:?} as it is");
                keymap.unknown.insert(id.clone(), text.clone());
                continue;
            };
            if text.trim().is_empty() {
                keymap.overrides.insert(action, None);
                continue;
            }
            if action.is_digits() {
                match parse_digits(text) {
                    Ok(mods) => {
                        keymap.overrides.insert(action, Some(Binding::Digits(mods)));
                    }
                    Err(error) => tracing::warn!("settings: ignoring hotkey {text:?} for {id}: {error}"),
                }
                continue;
            }
            match text.parse::<Chord>() {
                Ok(chord) if chord.is_escape() => {
                    tracing::warn!("settings: esc cannot be bound (for {id}); using the default");
                }
                Ok(chord) => {
                    keymap.overrides.insert(action, Some(Binding::Chord(chord)));
                }
                Err(error) => {
                    tracing::warn!("settings: ignoring hotkey {text:?} for {id}: {error}");
                }
            }
        }
        for action in Action::ALL {
            for chord in keymap.binding(action).map(Binding::chords).unwrap_or_default() {
                if let Some(first) = keymap.lookup(chord).filter(|first| *first != action) {
                    tracing::warn!(
                        "settings: {chord} is bound to both {} and {}; {} wins",
                        first.id(),
                        action.id(),
                        first.id()
                    );
                }
            }
        }
        keymap
    }

    /// What `settings.json` stores: the changes only, and what a newer build
    /// left that this one does not know.
    pub fn overrides(&self) -> BTreeMap<String, String> {
        let mut saved = self.unknown.clone();
        saved.extend(self.overrides.iter().map(|(action, binding)| {
            (action.id().to_string(), binding.map(|binding| binding.to_string()).unwrap_or_default())
        }));
        saved
    }

    /// The action's binding, if it has one.
    pub fn binding(&self, action: Action) -> Option<Binding> {
        match self.overrides.get(&action) {
            Some(binding) => *binding,
            None => Some(action.default_binding()),
        }
    }

    /// The action's key, if it has one and it is a single chord.
    pub fn chord(&self, action: Action) -> Option<Chord> {
        match self.binding(action)? {
            Binding::Chord(chord) => Some(chord),
            Binding::Digits(_) => None,
        }
    }

    /// The key that joins subroom `n`, if the digits are bound.
    pub fn digit(&self, n: u8) -> Option<Chord> {
        self.binding(Action::JoinSubroom)?.digit(n)
    }

    pub fn is_default(&self, action: Action) -> bool {
        !self.overrides.contains_key(&action)
    }

    /// Which action a chord means. For the subroom digits, the number is the
    /// chord's key ([`digit_of`]).
    pub fn lookup(&self, chord: Chord) -> Option<Action> {
        Action::ALL.into_iter().find(|action| self.takes(*action, chord))
    }

    /// Whether `action` is bound to `chord`, as its chord or one of its digits.
    fn takes(&self, action: Action, chord: Chord) -> bool {
        self.binding(action).is_some_and(|binding| binding.chords().contains(&chord))
    }

    /// The action other than `action` that already has `chord`.
    pub fn conflict(&self, action: Action, chord: Chord) -> Option<Action> {
        Action::ALL
            .into_iter()
            .find(|other| *other != action && self.takes(*other, chord))
    }

    /// Gives `action` a key as it was pressed. For the subroom digits the
    /// press is any digit with the modifiers wanted; its modifiers are kept.
    pub fn set(&mut self, action: Action, chord: Chord) -> Result<(), Refusal> {
        if chord.is_escape() {
            return Err(Refusal::Reserved);
        }
        let binding = if action.is_digits() {
            if digit_of(chord.key).is_none() {
                return Err(Refusal::NotADigit);
            }
            Binding::Digits(chord.mods)
        } else {
            Binding::Chord(chord)
        };
        self.set_binding(action, binding)
    }

    /// Gives `action` the binding, unless something else has any of its keys.
    pub fn set_binding(&mut self, action: Action, binding: Binding) -> Result<(), Refusal> {
        match binding {
            Binding::Chord(chord) if chord.is_escape() => return Err(Refusal::Reserved),
            Binding::Digits(mods) if mods.shift => return Err(Refusal::Shifted),
            _ => {}
        }
        if action.is_digits() != matches!(binding, Binding::Digits(_)) {
            return Err(Refusal::NotADigit);
        }
        for chord in binding.chords() {
            if let Some(other) = self.conflict(action, chord) {
                return Err(Refusal::Taken(other));
            }
        }
        if binding == action.default_binding() {
            self.overrides.remove(&action);
        } else {
            self.overrides.insert(action, Some(binding));
        }
        Ok(())
    }

    /// Leaves `action` with no key.
    pub fn unbind(&mut self, action: Action) {
        self.overrides.insert(action, None);
    }

    /// Back to the default key -- refused if another action has taken it
    /// meanwhile, rather than leaving one key on two actions.
    pub fn reset(&mut self, action: Action) -> Result<(), Refusal> {
        self.set_binding(action, action.default_binding())
    }

    /// Every action back to its default. What a newer build left is kept.
    pub fn reset_all(&mut self) {
        self.overrides.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chord(text: &str) -> Chord {
        text.parse().unwrap()
    }

    #[test]
    fn chords_parse_and_print_the_same() {
        for text in ["m", "cmd+shift+l", "ctrl+,", "f5", "space", "enter", "left", "alt+pageup", "ctrl+plus", "cmd+ctrl+alt+shift+k"] {
            assert_eq!(chord(text).to_string(), text, "{text}");
        }
    }

    #[test]
    fn parsing_is_lenient_about_spelling_and_order() {
        assert_eq!(chord("Shift + Command + L"), chord("cmd+shift+l"));
        assert_eq!(chord("control+option+x"), chord("ctrl+alt+x"));
        assert_eq!(chord("super+m"), chord("cmd+m"));
        assert_eq!(chord("escape"), chord("esc"));
        assert_eq!(chord("ctrl++"), chord("ctrl+plus"));
        assert_eq!(chord("M"), chord("m"));
    }

    #[test]
    fn nonsense_does_not_parse() {
        assert_eq!("".parse::<Chord>(), Err(ChordError::Empty));
        assert_eq!("cmd+".parse::<Chord>(), Err(ChordError::Empty));
        assert!(matches!("hyper+m".parse::<Chord>(), Err(ChordError::UnknownModifier(_))));
        assert!(matches!("cmd+banana".parse::<Chord>(), Err(ChordError::UnknownKey(_))));
        assert!(matches!("f25".parse::<Chord>(), Err(ChordError::UnknownKey(_))));
    }

    #[test]
    fn a_shifted_symbol_is_its_own_key() {
        let pressed = Chord::pressed(Mods::SHIFT, Key::Char('?'));
        assert_eq!(pressed.to_string(), "?");
        let letter = Chord::pressed(Mods::SHIFT.with(Mods::CMD), Key::from_char('L').unwrap());
        assert_eq!(letter.to_string(), "cmd+shift+l");
    }

    #[test]
    fn caps_read_as_each_platform_writes_them() {
        assert_eq!(chord("cmd+shift+l").label(true), "\u{21E7}\u{2318}L");
        assert_eq!(chord("ctrl+shift+l").label(false), "Ctrl+Shift+L");
        assert_eq!(chord("ctrl+,").label(false), "Ctrl+,");
        assert_eq!(chord("space").label(true), "Space");
        assert_eq!(chord("cmd+shift+l").caps(true), ["\u{21E7}", "\u{2318}", "L"]);
        assert_eq!(chord("ctrl+shift+l").caps(false), ["Ctrl", "Shift", "L"]);
        assert_eq!(chord("m").caps(true), ["M"]);
    }

    #[test]
    fn the_defaults_are_all_different() {
        let keymap = Keymap::default();
        for action in Action::ALL {
            for chord in action.default_binding().chords() {
                assert_eq!(keymap.lookup(chord), Some(action), "{chord}");
            }
        }
        let leave = if cfg!(target_os = "macos") { "cmd+shift+l" } else { "ctrl+shift+l" };
        assert_eq!(keymap.chord(Action::Leave), Some(chord(leave)));
    }

    #[test]
    fn compact_view_is_plain_c_and_stored_as_compact_view() {
        assert_eq!(Action::CompactView.id(), "compact_view");
        assert_eq!(Keymap::default().lookup(chord("c")), Some(Action::CompactView));
        assert_eq!(Action::CompactView.section(), Section::InACall);
    }

    #[test]
    fn ids_round_trip() {
        for action in Action::ALL {
            assert_eq!(Action::from_id(action.id()), Some(action));
        }
    }

    #[test]
    fn a_taken_key_is_refused_by_name() {
        let mut keymap = Keymap::default();
        assert_eq!(keymap.set(Action::ToggleMic, chord("v")), Err(Refusal::Taken(Action::ToggleCamera)));
        assert_eq!(keymap.chord(Action::ToggleMic), Some(chord("m")), "unchanged");
        assert_eq!(keymap.set(Action::ToggleMic, chord("esc")), Err(Refusal::Reserved));
    }

    #[test]
    fn set_unbind_and_reset() {
        let mut keymap = Keymap::default();
        assert_eq!(keymap.set(Action::ToggleMic, chord("k")), Ok(()));
        assert_eq!(keymap.lookup(chord("k")), Some(Action::ToggleMic));
        assert_eq!(keymap.lookup(chord("m")), None);
        assert!(!keymap.is_default(Action::ToggleMic));

        keymap.unbind(Action::ToggleCamera);
        assert_eq!(keymap.chord(Action::ToggleCamera), None);
        assert_eq!(keymap.lookup(chord("v")), None);
        // A freed default can be taken.
        assert_eq!(keymap.set(Action::ToggleMic, chord("v")), Ok(()));
        // And then its owner cannot reset onto it.
        assert_eq!(keymap.reset(Action::ToggleCamera), Err(Refusal::Taken(Action::ToggleMic)));

        assert_eq!(keymap.reset(Action::ToggleMic), Ok(()));
        assert!(keymap.is_default(Action::ToggleMic));
        keymap.reset_all();
        assert_eq!(keymap, Keymap::default());
    }

    #[test]
    fn setting_the_default_is_not_an_override() {
        let mut keymap = Keymap::default();
        keymap.set(Action::ToggleMic, chord("k")).unwrap();
        keymap.set(Action::ToggleMic, chord("m")).unwrap();
        assert!(keymap.overrides().is_empty());
    }

    #[test]
    fn overrides_round_trip_through_their_saved_form() {
        let mut keymap = Keymap::default();
        keymap.set(Action::ToggleMic, chord("ctrl+alt+m")).unwrap();
        keymap.unbind(Action::ShareScreen);
        let saved = keymap.overrides();
        assert_eq!(saved.get("toggle_mic").map(String::as_str), Some("ctrl+alt+m"));
        assert_eq!(saved.get("share_screen").map(String::as_str), Some(""));
        assert_eq!(saved.len(), 2, "only what changed");
        assert_eq!(Keymap::from_overrides(&saved), keymap);
    }

    #[test]
    fn a_bad_file_falls_back_to_defaults() {
        let saved: BTreeMap<String, String> = [
            ("toggle_mic", "hyper+m"),
            ("teleport", "t"),
            ("toggle_camera", "esc"),
            ("share_screen", "x"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let keymap = Keymap::from_overrides(&saved);
        assert_eq!(keymap.chord(Action::ToggleMic), Some(chord("m")));
        assert_eq!(keymap.chord(Action::ToggleCamera), Some(chord("v")));
        assert_eq!(keymap.chord(Action::ShareScreen), Some(chord("x")));
    }

    #[test]
    fn a_hand_made_clash_loads_and_the_first_action_wins() {
        let saved: BTreeMap<String, String> = [("toggle_camera".to_string(), "m".to_string())].into_iter().collect();
        let keymap = Keymap::from_overrides(&saved);
        assert_eq!(keymap.lookup(chord("m")), Some(Action::ToggleMic));
    }

    fn mac() -> &'static str {
        if cfg!(target_os = "macos") { "cmd" } else { "ctrl" }
    }

    #[test]
    fn the_subroom_defaults() {
        let keymap = Keymap::default();
        let m = mac();
        assert_eq!(keymap.lookup(chord(&format!("{m}+0"))), Some(Action::MainRoom));
        assert_eq!(keymap.lookup(chord(&format!("{m}+n"))), Some(Action::NewSubroom));
        for n in 1..=9 {
            assert_eq!(keymap.lookup(chord(&format!("{m}+{n}"))), Some(Action::JoinSubroom));
            assert_eq!(keymap.digit(n), Some(chord(&format!("{m}+{n}"))));
        }
        assert_eq!(keymap.digit(0), None);
        assert_eq!(keymap.digit(10), None);
        assert_eq!(keymap.lookup(chord("1")), None, "plain digits are free");
        assert_eq!(keymap.lookup(chord("j")), Some(Action::TileJoin));
        assert_eq!(keymap.lookup(chord("i")), Some(Action::TileInvite));
    }

    #[test]
    fn the_digits_are_one_row_drawn_as_one_range() {
        assert_eq!(Binding::Digits(Mods::CMD).caps(true), ["\u{2318}", "1\u{2013}9"]);
        assert_eq!(Binding::Digits(Mods::CTRL).caps(false), ["Ctrl", "1\u{2013}9"]);
        assert_eq!(Binding::Digits(Mods::NONE).caps(false), ["1\u{2013}9"]);
        assert_eq!(Binding::Digits(Mods::CTRL.with(Mods::CMD)).to_string(), "cmd+ctrl+digit");
        assert_eq!(Binding::Digits(Mods::NONE).to_string(), "digit");
    }

    #[test]
    fn the_digits_take_their_modifier_from_a_press() {
        let mut keymap = Keymap::default();
        assert_eq!(keymap.set(Action::JoinSubroom, chord("alt+5")), Ok(()));
        assert_eq!(keymap.lookup(chord("alt+1")), Some(Action::JoinSubroom));
        assert_eq!(keymap.lookup(chord("alt+9")), Some(Action::JoinSubroom));
        assert_eq!(keymap.lookup(chord(&format!("{}+1", mac()))), None, "the old modifier is free");
        assert_eq!(keymap.overrides().get("join_subroom").map(String::as_str), Some("alt+digit"));
        // Plain digits are a choice like any plain key.
        assert_eq!(keymap.set(Action::JoinSubroom, chord("3")), Ok(()));
        assert_eq!(keymap.lookup(chord("3")), Some(Action::JoinSubroom));
        assert_eq!(keymap.overrides().get("join_subroom").map(String::as_str), Some("digit"));
    }

    #[test]
    fn the_digits_refuse_what_is_not_a_digit_and_shift() {
        let mut keymap = Keymap::default();
        assert_eq!(keymap.set(Action::JoinSubroom, chord("cmd+k")), Err(Refusal::NotADigit));
        assert_eq!(keymap.set(Action::JoinSubroom, chord("cmd+0")), Err(Refusal::NotADigit));
        assert_eq!(keymap.set(Action::JoinSubroom, chord("cmd+!")), Err(Refusal::NotADigit));
        assert_eq!(
            keymap.set_binding(Action::JoinSubroom, Binding::Digits(Mods::CMD.with(Mods::SHIFT))),
            Err(Refusal::Shifted)
        );
        assert_eq!(keymap.set(Action::JoinSubroom, chord("cmd+shift+1")), Err(Refusal::Shifted));
        assert!(keymap.is_default(Action::JoinSubroom), "unchanged");
    }

    #[test]
    fn a_digit_is_refused_to_another_action_by_the_family_name() {
        let mut keymap = Keymap::default();
        let three = chord(&format!("{}+3", mac()));
        assert_eq!(keymap.set(Action::ToggleMic, three), Err(Refusal::Taken(Action::JoinSubroom)));
        // Free once the digits move.
        keymap.set(Action::JoinSubroom, chord("alt+1")).unwrap();
        assert_eq!(keymap.set(Action::ToggleMic, three), Ok(()));
        // And then the digits cannot come back onto it.
        assert_eq!(keymap.reset(Action::JoinSubroom), Err(Refusal::Taken(Action::ToggleMic)));
    }

    #[test]
    fn the_digits_are_refused_where_one_of_them_is_taken() {
        let mut keymap = Keymap::default();
        keymap.set(Action::ToggleMic, chord("alt+7")).unwrap();
        assert_eq!(keymap.set(Action::JoinSubroom, chord("alt+1")), Err(Refusal::Taken(Action::ToggleMic)));
        assert!(keymap.is_default(Action::JoinSubroom));
        // A modifier that only takes 0 is fine: 0 is not one of the nine.
        keymap.set(Action::ToggleMic, chord("alt+0")).unwrap();
        assert_eq!(keymap.set(Action::JoinSubroom, chord("alt+1")), Ok(()));
    }

    #[test]
    fn the_digits_round_trip_and_a_bad_value_costs_only_itself() {
        let saved: BTreeMap<String, String> = [
            ("join_subroom", "Ctrl + Alt + Digit"),
            ("main_room", "f2"),
        ]
        .into_iter()
        .map(|(a, b)| (a.to_string(), b.to_string()))
        .collect();
        let keymap = Keymap::from_overrides(&saved);
        assert_eq!(keymap.binding(Action::JoinSubroom), Some(Binding::Digits(Mods::CTRL.with(Mods { alt: true, ..Mods::NONE }))));
        assert_eq!(Keymap::from_overrides(&keymap.overrides()), keymap);

        for bad in ["cmd+1", "cmd+shift+digit", "hyper+digit", "digits", "cmd+"] {
            let saved: BTreeMap<String, String> = [
                ("join_subroom".to_string(), bad.to_string()),
                ("toggle_mic".to_string(), "k".to_string()),
            ]
            .into();
            let keymap = Keymap::from_overrides(&saved);
            assert!(keymap.is_default(Action::JoinSubroom), "{bad}");
            assert_eq!(keymap.chord(Action::ToggleMic), Some(chord("k")), "{bad}");
        }
        let saved: BTreeMap<String, String> = [("join_subroom".to_string(), String::new())].into();
        assert_eq!(Keymap::from_overrides(&saved).binding(Action::JoinSubroom), None, "unbound");
    }

    #[test]
    fn a_newer_builds_entries_survive_a_save_here() {
        let saved: BTreeMap<String, String> = [
            ("teleport".to_string(), "t".to_string()),
            ("toggle_mic".to_string(), "k".to_string()),
        ]
        .into();
        let mut keymap = Keymap::from_overrides(&saved);
        keymap.set(Action::ToggleCamera, chord("x")).unwrap();
        let back = keymap.overrides();
        assert_eq!(back.get("teleport").map(String::as_str), Some("t"));
        assert_eq!(back.get("toggle_mic").map(String::as_str), Some("k"));
        assert_eq!(back.get("toggle_camera").map(String::as_str), Some("x"));
        keymap.reset_all();
        assert_eq!(keymap.overrides().get("teleport").map(String::as_str), Some("t"));
        assert_eq!(keymap.lookup(chord("t")), None, "kept, never acted on");
    }

    #[test]
    fn todays_file_loads_unchanged() {
        // What a build before the subroom keys wrote: nothing of it is lost.
        let saved: BTreeMap<String, String> = [
            ("toggle_mic".to_string(), "ctrl+alt+m".to_string()),
            ("share_screen".to_string(), String::new()),
            ("open_settings".to_string(), "f1".to_string()),
        ]
        .into();
        let keymap = Keymap::from_overrides(&saved);
        assert_eq!(keymap.overrides(), saved);
    }

    #[test]
    fn digits_are_read_from_their_key() {
        assert_eq!(digit_of(Key::Char('1')), Some(1));
        assert_eq!(digit_of(Key::Char('9')), Some(9));
        assert_eq!(digit_of(Key::Char('0')), None);
        assert_eq!(digit_of(Key::Char('a')), None);
        assert_eq!(digit_of(Key::F(1)), None);
        // A digit is not shifted away: it has no case, and pressed() only
        // drops Shift from such a key, which a digit with Shift never is.
        assert_eq!(Chord::pressed(Mods::CMD, Key::Char('1')).to_string(), "cmd+1");
    }

    #[test]
    fn a_top_row_digit_with_cmd_or_ctrl_goes_by_position() {
        let one = Some(Key::Char('1'));
        let amp = Some(Key::Char('&'));
        // AZERTY: the key that types `&` is the 1 key.
        assert_eq!(read_key(Mods::CMD, amp, one), one);
        assert_eq!(read_key(Mods::CTRL, amp, one), one);
        // US: the character is the digit already.
        assert_eq!(read_key(Mods::CMD, one, one), one);
    }

    #[test]
    fn plain_and_shifted_keys_still_go_by_their_character() {
        let one = Some(Key::Char('1'));
        let amp = Some(Key::Char('&'));
        let bang = Some(Key::Char('!'));
        assert_eq!(read_key(Mods::NONE, amp, one), amp, "plain");
        assert_eq!(read_key(Mods::SHIFT, bang, one), bang, "shifted");
        assert_eq!(read_key(Mods::CMD.with(Mods::SHIFT), bang, one), bang, "cmd+shift: as before");
        // Letters are not touched by the digit rule.
        let q = Some(Key::Char('q'));
        let a = Some(Key::Char('a'));
        assert_eq!(read_key(Mods::CMD, a, q), a);
        // A key with no position to read keeps its character.
        let comma = Some(Key::Char(','));
        assert_eq!(read_key(Mods::CMD, comma, None), comma);
    }

    #[test]
    fn alt_goes_by_position_as_before() {
        let l = Some(Key::Char('l'));
        let not = Some(Key::Char('\u{ac}'));
        assert_eq!(read_key(Mods { alt: true, ..Mods::NONE }, not, l), l);
        assert_eq!(read_key(Mods { alt: true, ..Mods::NONE }, not, None), not);
    }
}

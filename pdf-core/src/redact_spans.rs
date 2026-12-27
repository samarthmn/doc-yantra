//! Zone 1 — what the texts on a page say about the code-to-text table of a font.
//!
//! Some programs shape text in syllables. They give a letter the text of the
//! syllable that used it first, and put the right text around every later use
//! where that is wrong (`/ActualText`). Once content was dropped, the first use
//! may be gone. [`Compared::text`] then says which text the program would have
//! given to the letter if the document had only ever had the text it has now.

use std::collections::{BTreeMap, BTreeSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use lopdf::ObjectId;
use unicode_normalization::UnicodeNormalization;
use unicode_normalization::char::is_combining_mark;

use crate::redact_pure::CodeKey;

/// Most letters, and most characters, of one syllable. Longer texts do not
/// come from a program that works in syllables.
const MAX_SYLLABLE: usize = 12;

/// Most different syllables of one document.
const MAX_SYLLABLES: usize = 1_000_000;

/// How often a code is drawn inside texts of syllables, and what they say.
#[derive(Debug, Clone, Default)]
struct TextUse {
    count: u64,
    /// The table lists a text for the code that is no part of such a text.
    is_doubtful: bool,
    /// The first text that stands for this code alone.
    alone: Option<String>,
    /// The first text that the code has on its own, with one around it or not.
    own: Option<String>,
    /// The text of the code in the first syllable that has it, if any.
    first: Option<Option<String>>,
}

/// A code of a font.
pub(crate) type Letter = (ObjectId, CodeKey);

/// All syllables of a document.
#[derive(Debug, Default)]
pub(crate) struct Syllables {
    uses: BTreeMap<Letter, TextUse>,
    /// Stands for every different syllable.
    seen: BTreeSet<u64>,
    /// Fonts whose table lists texts of syllables, or leaves them out. Other
    /// tables list what each letter is on its own, which is always right.
    by_syllable: BTreeSet<ObjectId>,
    /// Fonts whose table has another text for a letter than the page has.
    corrected: BTreeSet<ObjectId>,
    /// The letters without a text that follow a letter with the text of a
    /// syllable, each different sequence once.
    groups: BTreeMap<Letter, BTreeSet<u64>>,
}

/// The texts of a table that lists syllables: the first letter of a syllable
/// then has the text of all of it, and the others have none. Whether the text
/// is that of the letter alone cannot be seen, unless texts on the page say it.
#[derive(Debug)]
pub(crate) struct JoinedTexts {
    /// How many letters may follow each letter that has the text of several
    /// characters, a combining one among them.
    followers: BTreeMap<CodeKey, usize>,
    /// All codes with a text.
    with_text: BTreeSet<CodeKey>,
}

impl JoinedTexts {
    /// `None` when no text looks like one of a syllable.
    pub(crate) fn new(listed: BTreeMap<CodeKey, String>) -> Option<Self> {
        // Some programs list a control character or a stand-in for no text.
        let is_text = |character: char| !character.is_control() && character != '\u{FFFD}';
        let has_text = |text: &str| text.chars().any(is_text);
        // Some tables list codes with another number of bytes.
        let any_length = |code: CodeKey| CodeKey { len: 0, ..code };
        let followers: BTreeMap<CodeKey, usize> = listed
            .iter()
            .filter(|(_, text)| {
                text.chars().nth(1).is_some() && text.chars().any(is_combining_mark)
            })
            .map(|(code, text)| (any_length(*code), text.nfkd().count() - 1))
            .collect();
        (!followers.is_empty()).then(|| Self {
            followers,
            with_text: listed
                .iter()
                .filter(|(_, text)| has_text(text))
                .map(|(code, _)| any_length(*code))
                .collect(),
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.followers.len() + self.with_text.len()
    }

    fn followers(&self, code: CodeKey) -> Option<usize> {
        let code = CodeKey { len: 0, ..code };
        self.followers.get(&code).copied()
    }

    fn has_text(&self, code: CodeKey) -> bool {
        self.with_text.contains(&CodeKey { len: 0, ..code })
    }
}

/// A letter with the text of a syllable, and the letters after it that have
/// none.
#[derive(Debug)]
pub(crate) struct Group {
    first: Letter,
    others: Vec<CodeKey>,
    most: usize,
}

impl Group {
    /// `None` when the letter does not start one.
    pub(crate) fn new(first: Letter, texts: &JoinedTexts) -> Option<Self> {
        texts.followers(first.1).map(|most| Self {
            first,
            others: Vec::new(),
            most,
        })
    }

    /// `false` when the letter does not belong to the group.
    pub(crate) fn add(&mut self, letter: Letter, texts: &JoinedTexts) -> bool {
        let belongs =
            letter.0 == self.first.0 && self.others.len() < self.most && !texts.has_text(letter.1);
        if belongs {
            self.others.push(letter.1);
        }
        belongs
    }
}

/// What can be said about the text of a letter.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum KnownText {
    /// The table is right.
    AsListed,
    /// The texts around all remaining uses say this.
    Given(Option<String>),
    /// The table may only be right about text that is gone.
    Unknown,
}

/// The syllables of the untouched file and those of now.
pub(crate) struct Compared<'a> {
    before: &'a Syllables,
    after: &'a Syllables,
    /// Some letters stand outside of syllables now that did not before.
    lost_texts: bool,
    /// Fonts that number their letters as they come.
    by_first_use: BTreeSet<ObjectId>,
}

impl<'a> Compared<'a> {
    /// `drawn`: how often a letter was drawn in the untouched file and is now,
    /// inside syllables or not. `by_first_use`: the fonts for which `after` has
    /// all letters noted.
    pub(crate) fn new(
        before: &'a Syllables,
        after: &'a Syllables,
        by_first_use: BTreeSet<ObjectId>,
        drawn: impl Fn(Letter) -> [u64; 2],
    ) -> Self {
        let lost_texts = before.uses.keys().any(|letter| {
            let [old, new] = drawn(*letter);
            new.saturating_sub(after.count(*letter)) > old.saturating_sub(before.count(*letter))
        });
        Self {
            before,
            after,
            lost_texts,
            by_first_use,
        }
    }

    /// The text of a letter that is now drawn `drawn` times.
    pub(crate) fn text(&self, letter: Letter, drawn: u64) -> KnownText {
        if self.by_first_use.contains(&letter.0)
            && let Some(uses) = self.after.uses.get(&letter)
            && uses.own.is_some()
            && !(self.lost_texts && uses.count < drawn && self.before.is_doubtful(letter))
        {
            return KnownText::Given(uses.own.clone());
        }
        if !self.before.by_syllable.contains(&letter.0) {
            // The text may be that of a syllable that is gone. A letter that
            // nothing follows has its own.
            let groups = |all: &'a Syllables| all.groups.get(&letter).into_iter().flatten();
            let kept: BTreeSet<&u64> = groups(self.after).collect();
            return match groups(self.before).all(|group| kept.contains(group)) {
                true => KnownText::AsListed,
                false => KnownText::Unknown,
            };
        }
        match self.after.uses.get(&letter) {
            Some(uses) if uses.count >= drawn => {
                KnownText::Given(uses.alone.clone().or(uses.first.clone().flatten()))
            }
            _ if self.lost_texts && self.before.is_doubtful(letter) => KnownText::Unknown,
            // Some uses have no text around them because the table is right.
            _ => KnownText::AsListed,
        }
    }
}

impl Syllables {
    fn count(&self, letter: Letter) -> u64 {
        self.uses.get(&letter).map_or(0, |uses| uses.count)
    }

    fn is_doubtful(&self, letter: Letter) -> bool {
        self.uses.get(&letter).is_some_and(|uses| uses.is_doubtful)
    }

    /// Fonts whose table has another text for a letter than the page has.
    pub(crate) fn corrected(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.corrected.iter().chain(&self.by_syllable).copied()
    }

    /// Notes the text of a letter that has none around it.
    pub(crate) fn note_plain(&mut self, letter: Letter, listed: Option<&str>) {
        let uses = self.uses.entry(letter).or_default();
        if uses.own.is_none() {
            uses.own = listed.map(str::to_string);
        }
    }

    /// Notes a group unless it is only its first letter. `true`: it is new.
    pub(crate) fn note_group(&mut self, group: &Group) -> bool {
        if group.others.is_empty() {
            return false;
        }
        let mut hasher = DefaultHasher::new();
        for code in &group.others {
            (code.len, code.value).hash(&mut hasher);
        }
        let groups = self.groups.entry(group.first).or_default();
        groups.insert(hasher.finish())
    }

    /// Notes a syllable for each of its letters. `source`: the syllables of the
    /// untouched file; one that is not there has lost letters, and then its
    /// text does not count. `false`: there are too many.
    pub(crate) fn note(&mut self, syllable: Syllable, source: Option<&Self>) -> bool {
        // Only letters outside ASCII are ever made of several glyphs.
        if syllable.is_other || syllable.letters.len() > 1 && syllable.text.is_ascii() {
            return true;
        }
        let key = syllable.key();
        if source.is_some_and(|source| !source.seen.contains(&key)) {
            return true;
        }
        self.seen.insert(key);
        let Syllable { text, letters, .. } = syllable;
        let expected = characters(&text);
        let listed: String = letters
            .iter()
            .filter_map(|(_, listed)| listed.as_deref())
            .collect();
        let is_right = characters(&listed) == expected;
        let is_alone = letters.len() == 1;
        for (index, (letter, listed)) in letters.into_iter().enumerate() {
            let uses = self.uses.entry(letter).or_default();
            uses.count += 1;
            let is_doubtful = listed.as_deref().is_some_and(|listed| {
                let mut listed = characters(listed).into_iter();
                !listed.all(|character| expected.contains(&character))
            });
            uses.is_doubtful |= is_doubtful;
            // The first letter of a syllable takes the text of all of it.
            let is_first = index == 0 && !is_alone;
            let has_one = |listed: &String| listed.chars().count() == 1;
            if is_doubtful || is_first && !listed.as_ref().is_some_and(has_one) {
                self.by_syllable.insert(letter.0);
            }
            if is_alone && uses.own.is_none() {
                uses.own = Some(text.clone());
            }
            if is_alone && listed.as_deref() != Some(text.as_str()) {
                self.corrected.insert(letter.0);
            }
            let own = match is_right {
                true => listed,
                false => (index == 0).then(|| text.clone()),
            };
            if is_alone && uses.alone.is_none() {
                uses.alone.clone_from(&own);
            }
            uses.first.get_or_insert(own);
        }
        self.seen.len() <= MAX_SYLLABLES
    }
}

/// The letters of one text while it is read.
#[derive(Debug)]
pub(crate) struct Syllable {
    text: String,
    /// The letters with the texts that the tables of their fonts list.
    letters: Vec<(Letter, Option<String>)>,
    /// It is too long, or drawn with a font without a table.
    is_other: bool,
}

impl Syllable {
    /// `text`: the bytes of `/ActualText`.
    pub(crate) fn new(text: &[u8]) -> Self {
        let is_long = text.len() > MAX_SYLLABLE * 4;
        let text = if is_long { None } else { text_of(text) }.unwrap_or_default();
        Self {
            is_other: text.is_empty() || text.chars().count() > MAX_SYLLABLE,
            text,
            letters: Vec::new(),
        }
    }

    pub(crate) fn wants_letters(&self) -> bool {
        !self.is_other
    }

    /// A letter; `listed` is `None` when its font has no table.
    pub(crate) fn add(&mut self, letter: Letter, listed: Option<Option<String>>) {
        match listed {
            Some(listed) if self.letters.len() < MAX_SYLLABLE => {
                self.letters.push((letter, listed));
            }
            _ => self.is_other = true,
        }
    }

    fn key(&self) -> u64 {
        let mut hasher = DefaultHasher::new();
        self.text.hash(&mut hasher);
        for ((font, code), _) in &self.letters {
            (font, code.len, code.value).hash(&mut hasher);
        }
        hasher.finish()
    }
}

/// The characters of a text in a fixed order, to compare two spellings. Some
/// programs list the letters of a line from left to right, and some list a
/// control character for a letter without a text.
fn characters(text: &str) -> Vec<char> {
    let mut all: Vec<char> = text
        .nfkd()
        .filter(|character| !character.is_whitespace() && !character.is_control())
        .map(|character| match character {
            // A soft hyphen and a hyphen that does not break look alike.
            '\u{AD}' | '\u{2010}' | '\u{2011}' => '-',
            other => other,
        })
        .collect();
    all.sort_unstable();
    all
}

/// The text of a string outside page content.
pub(crate) fn text_of(bytes: &[u8]) -> Option<String> {
    if let Some(units) = bytes.strip_prefix(&[0xFE, 0xFF]) {
        let units: Vec<u16> = units
            .chunks_exact(2)
            .map(|pair| u16::from_be_bytes([pair[0], pair[1]]))
            .collect();
        return String::from_utf16(&units).ok();
    }
    match bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        Some(text) => String::from_utf8(text.to_vec()).ok(),
        None => Some(bytes.iter().copied().map(char::from).collect()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FONT: ObjectId = (7, 0);

    /// A text, and its codes with the texts that the table lists.
    type Example<'a> = (&'a str, &'a [(u32, Option<&'a str>)]);

    fn letter(code: u32) -> Letter {
        (
            FONT,
            CodeKey {
                len: 1,
                value: code,
            },
        )
    }

    fn syllable(text: &str, letters: &[(u32, Option<&str>)]) -> Syllable {
        let units = text.encode_utf16().flat_map(u16::to_be_bytes);
        let bytes: Vec<u8> = [0xFE, 0xFF].into_iter().chain(units).collect();
        let mut syllable = Syllable::new(&bytes);
        for (code, listed) in letters {
            syllable.add(letter(*code), Some(listed.map(str::to_string)));
        }
        syllable
    }

    fn syllables(all: &[Example<'_>], source: Option<&Syllables>) -> Syllables {
        let mut found = Syllables::default();
        for (text, letters) in all {
            assert!(found.note(syllable(text, letters), source));
        }
        found
    }

    fn given(text: &str) -> KnownText {
        KnownText::Given(Some(text.to_string()))
    }

    #[test]
    fn a_letter_gets_the_text_of_its_remaining_uses() {
        // The table lists the syllable that is gone for code 1.
        let gone: Example<'_> = ("\u{915}\u{940}", &[(1, Some("\u{915}\u{940}")), (3, None)]);
        let first: Example<'_> = ("\u{915}\u{93E}", &[(1, Some("\u{915}\u{940}")), (2, None)]);
        let alone: Example<'_> = ("\u{915}", &[(1, Some("\u{915}\u{940}"))]);
        let before = syllables(&[gone, first, alone], None);

        let after = syllables(&[first], Some(&before));
        let compared = Compared::new(&before, &after, BTreeSet::new(), |_| [1, 1]);
        assert_eq!(compared.text(letter(1), 1), given("\u{915}\u{93E}"));
        assert_eq!(compared.text(letter(2), 1), KnownText::Given(None));

        let after = syllables(&[first, alone], Some(&before));
        let compared = Compared::new(&before, &after, BTreeSet::new(), |_| [1, 1]);
        assert_eq!(compared.text(letter(1), 2), given("\u{915}"));
    }

    #[test]
    fn a_text_that_only_fitted_other_text_is_not_known() {
        let gone: Example<'_> = ("\u{915}\u{940}", &[(1, Some("\u{915}\u{940}")), (3, None)]);
        let alone: Example<'_> = ("\u{915}", &[(1, Some("\u{915}\u{940}"))]);
        let before = syllables(&[gone, alone], None);
        // The letter is still there, but the text around it is not.
        let after = Syllables::default();
        let compared = Compared::new(&before, &after, BTreeSet::new(), |(_, code)| {
            match code.value {
                1 => [2, 1],
                _ => [1, 0],
            }
        });
        assert_eq!(compared.text(letter(1), 1), KnownText::Unknown);
        assert_eq!(compared.text(letter(9), 1), KnownText::AsListed);
    }

    #[test]
    fn a_table_of_syllables_needs_the_syllables_when_no_text_is_around() {
        let table = [
            (1, "\u{915}\u{940}"),
            (2, "\u{FFFD}"),
            (3, "\u{92E}"),
            (4, "\0"),
        ];
        let table = table.map(|(code, text)| (letter(code).1, text.to_string()));
        let texts = JoinedTexts::new(table.into()).expect("a syllable");
        let drawn = |codes: &[u32]| {
            let mut found = Syllables::default();
            let mut open: Option<Group> = None;
            for code in codes {
                let letter = letter(*code);
                if !open.as_mut().is_some_and(|group| group.add(letter, &texts)) {
                    let done = std::mem::replace(&mut open, Group::new(letter, &texts));
                    done.iter().for_each(|group| {
                        found.note_group(group);
                    });
                }
            }
            open.iter().for_each(|group| {
                found.note_group(group);
            });
            found
        };
        // Code 2 is a vowel sign and 4 another one; code 1 is also used alone.
        let source = drawn(&[1, 2, 3, 1, 3, 1, 4, 3]);
        for (kept, expected) in [
            (&[1, 2, 1, 4, 1, 3][..], KnownText::AsListed),
            (&[1, 2, 3], KnownText::Unknown),
            (&[1, 3], KnownText::Unknown),
        ] {
            let kept = drawn(kept);
            let compared = Compared::new(&source, &kept, BTreeSet::new(), |_| [1, 1]);
            assert_eq!(compared.text(letter(1), 1), expected);
            assert_eq!(compared.text(letter(3), 1), KnownText::AsListed);
        }
        assert!(JoinedTexts::new([(letter(1).1, "ffi".to_string())].into()).is_none());
    }

    #[test]
    fn a_table_of_single_letters_stays() {
        let marks: Example<'_> = (
            "\u{930}\u{94D}\u{92E}\u{93E}",
            &[(1, Some("\u{92E}")), (2, Some("\u{93E}")), (3, Some("\0"))],
        );
        let found = syllables(&[marks], None);
        let compared = Compared::new(&found, &found, BTreeSet::new(), |_| [1, 1]);
        for code in 1..4 {
            assert_eq!(compared.text(letter(code), 1), KnownText::AsListed);
        }
    }

    #[test]
    fn a_syllable_that_lost_a_letter_does_not_count() {
        let whole: Example<'_> = (
            "\u{930}\u{93E}",
            &[(1, Some("\u{930}")), (2, Some("\u{93E}"))],
        );
        let before = syllables(&[whole], None);
        let after = syllables(&[("\u{930}\u{93E}", &whole.1[..1])], Some(&before));
        assert_eq!(after.count(letter(1)), 0);
        let compared = Compared::new(&before, &after, BTreeSet::new(), |_| [1, 1]);
        assert_eq!(compared.text(letter(1), 1), KnownText::AsListed);
    }

    #[test]
    fn hyphens_words_and_long_texts_are_not_syllables() {
        let hyphen: Example<'_> = ("\u{AD}", &[(1, Some("-"))]);
        let word: Example<'_> = ("100", &[(2, Some("I")), (3, Some("O"))]);
        let found = syllables(&[hyphen, word], None);
        let compared = Compared::new(&found, &found, BTreeSet::new(), |_| [1, 1]);
        assert_eq!(compared.text(letter(1), 1), KnownText::AsListed);
        assert_eq!(compared.text(letter(2), 1), KnownText::AsListed);
        assert!(!Syllable::new(&[b'a'; 13]).wants_letters());
        assert!(!Syllable::new(b"").wants_letters());
    }
}

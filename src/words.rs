//! The user's own words: hints for the speech model, and replacements for what it still mishears.

use serde::{Deserialize, Serialize};

use crate::speech::clean;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Word {
    pub write: String,
    /// What the model hears instead, may be empty.
    pub heard: String,
}

impl Word {
    /// None without anything to write.
    pub fn new(write: &str, heard: &str) -> Option<Self> {
        // One line each: a newline would press Enter for the user.
        let (write, heard) = (clean(write), clean(heard));
        (!write.is_empty()).then_some(Self { write, heard })
    }
}

/// Words for the model to listen for. One it cannot spell would switch off all of them.
pub fn hints(words: &[Word]) -> String {
    let plain = |c: char| (c.is_alphabetic() && c < '\u{180}') || " '-.".contains(c);
    let hints: Vec<&str> = words
        .iter()
        .map(|word| word.write.as_str())
        .filter(|w| w.chars().all(plain) && w.contains(char::is_alphabetic))
        // A longer one is a text to fill in, not something people say.
        .filter(|w| w.split(' ').count() <= 4)
        .collect();
    hints.join("/")
}

/// Writes the user's words where they were misheard or have other capitals.
pub fn apply(words: &[Word], text: &str) -> String {
    let mut rules: Vec<(Vec<char>, &str)> = words
        .iter()
        .map(|w| (if w.heard.is_empty() { &w.write } else { &w.heard }, w.write.as_str()))
        .map(|(heard, write)| (heard.chars().collect(), write))
        .filter(|(heard, _): &(Vec<char>, _)| !heard.is_empty())
        .collect();
    // "New York City" goes before "New York".
    rules.sort_by_key(|(heard, _)| std::cmp::Reverse(heard.len()));

    let text: Vec<char> = text.chars().collect();
    let mut result = String::new();
    let mut at = 0;
    while at < text.len() {
        let found = rules.iter().find(|(heard, _)| {
            let end = at + heard.len();
            end <= text.len()
                && text[at..end].iter().zip(heard).all(|(a, b)| same(*a, *b))
                && starts_word(&text, at)
                && ends_word(&text, end)
        });
        let Some((heard, write)) = found else {
            result.push(text[at]);
            at += 1;
            continue;
        };
        // At the start of a sentence, unless the word has its own capitals like iPhone.
        if text[at].is_uppercase() && !write.contains(char::is_uppercase) {
            let mut rest = write.chars();
            result.extend(rest.next().into_iter().flat_map(char::to_uppercase));
            result.push_str(rest.as_str());
        } else {
            result.push_str(write);
        }
        at += heard.len();
    }
    result
}

fn same(a: char, b: char) -> bool {
    a == b || a.to_lowercase().eq(b.to_lowercase())
}

fn is_apostrophe(c: Option<&char>) -> bool {
    matches!(c, Some('\'' | '’'))
}

fn is_letter(c: Option<&char>) -> bool {
    c.is_some_and(|c| c.is_alphanumeric())
}

/// The "t" of "don't" is not a word.
fn starts_word(text: &[char], at: usize) -> bool {
    let before = |n: usize| at.checked_sub(n).and_then(|i| text.get(i));
    !is_letter(before(1)) && !(is_apostrophe(before(1)) && is_letter(before(2)))
}

/// Nor is the "can" of "can't", but the name in "Siobhan's" is.
fn ends_word(text: &[char], end: usize) -> bool {
    let next = |n: usize| text.get(end + n);
    let possessive = matches!(next(1), Some('s')) && !is_letter(next(2));
    !is_letter(next(0)) && !(is_apostrophe(next(0)) && is_letter(next(1)) && !possessive)
}

/// The word that would have avoided a correction, when it was one short change.
pub fn suggest(old: &str, new: &str) -> Option<Word> {
    let mut old: Vec<&str> = old.split_whitespace().collect();
    let mut new: Vec<&str> = new.split_whitespace().collect();
    let same = old.iter().zip(&new).take_while(|(a, b)| a == b).count();
    old.drain(..same);
    new.drain(..same);
    while !old.is_empty() && old.last() == new.last() {
        old.pop();
        new.pop();
    }
    if old.len() > 4 || new.len() > 4 {
        return None;
    }
    let trim = |words: &[&str]| words.join(" ").trim_matches(|c| ".,;:!?¿¡\"()".contains(c)).to_owned();
    let (heard, write) = (trim(&old), trim(&new));
    (heard != write && !heard.is_empty()).then(|| Word::new(&write, &heard)).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(write: &str, heard: &str) -> Word {
        Word::new(write, heard).unwrap()
    }

    #[test]
    fn only_whole_words_are_replaced() {
        let words = [word("Quillkey", "quill lakey"), word("dog", "cat"), word("could", "can")];
        let text = apply(&words, "Quill Lakey, the cat. Category, can't concat! Quill lakey's cat");
        assert_eq!(text, "Quillkey, the dog. Category, can't concat! Quillkey's dog");
    }

    #[test]
    fn capitals_follow_the_word_or_the_sentence() {
        let words = [word("GitHub", ""), word("iPhone", ""), word("going to", "gonna")];
        let text = apply(&words, "Gonna open github on my Iphone, gonna wait. ");
        assert_eq!(text, "Going to open GitHub on my iPhone, going to wait. ");
    }

    #[test]
    fn the_longest_word_wins_and_nothing_is_replaced_twice() {
        let words = [word("b", "a"), word("a", "b"), word("NYC", "new york city"), word("NY", "new york")];
        assert_eq!(apply(&words, "a b new york city new york"), "b a NYC NY");
    }

    #[test]
    fn no_word_can_press_enter() {
        let words = [word("one\r\ntwo\t", " x\n")];
        assert_eq!(apply(&words, "x"), "one two");
        assert!(Word::new(" \n", "x").is_none());
    }

    #[test]
    fn hints_leave_out_what_the_model_cannot_spell() {
        let words = [word("Siobhan", ""), word("C++", "see plus"), word("日本", ""), word("Dr. O'Neil-Peña", "")];
        assert_eq!(hints(&words), "Siobhan/Dr. O'Neil-Peña");
        assert_eq!(hints(&[]), "");
    }

    #[test]
    fn a_correction_suggests_the_changed_words() {
        let old = "I opened the Quill Lakey, settings.";
        assert_eq!(suggest(old, "I opened the Quillkey, settings."), Some(word("Quillkey", "Quill Lakey")));
        assert_eq!(suggest("use github", "use GitHub"), Some(word("GitHub", "github")));
        assert_eq!(suggest("same text", "same text"), None);
        assert_eq!(suggest("the end", "the very end"), None);
        assert_eq!(suggest("the end", "the end."), None);
        assert_eq!(suggest("a b c d e f", "g h i j k l"), None);
    }
}

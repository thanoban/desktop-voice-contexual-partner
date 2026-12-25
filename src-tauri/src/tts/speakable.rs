//! Turns streamed model text into phrases worth speaking: code blocks, links,
//! markup and emoji are removed, and text is released at natural pauses.

const FENCE: &str = "```";
const MIN_PHRASE_CHARS: usize = 14;
const MAX_PHRASE_CHARS: usize = 240;
const ABBREVIATIONS: [&str; 14] = [
    "mr", "mrs", "ms", "dr", "prof", "st", "vs", "etc", "e.g", "i.e", "no", "approx", "jr", "sr",
];

#[derive(Default)]
pub struct PhraseSplitter {
    raw: String,
    text: String,
    in_code: bool,
}

impl PhraseSplitter {
    /// Add streamed text and return phrases that are now complete.
    pub fn push(&mut self, token: &str) -> Vec<String> {
        self.raw.push_str(token);
        self.strip_code(false);
        self.take_phrases()
    }

    /// Return whatever is left once the reply has ended.
    pub fn finish(&mut self) -> Vec<String> {
        self.strip_code(true);
        let mut phrases = self.take_phrases();
        phrases.extend(clean(&std::mem::take(&mut self.text)));
        phrases
    }

    fn strip_code(&mut self, end: bool) {
        loop {
            match (self.raw.find(FENCE), self.in_code) {
                (Some(at), false) => {
                    self.text.push_str(&self.raw[..at]);
                    self.text.push('\n');
                    self.raw.drain(..at + FENCE.len());
                    self.in_code = true;
                }
                (Some(at), true) => {
                    self.raw.drain(..at + FENCE.len());
                    self.in_code = false;
                }
                (None, in_code) => {
                    // A fence may be split across tokens; keep trailing backticks.
                    let kept = if end {
                        0
                    } else {
                        self.raw.len() - self.raw.trim_end_matches('`').len()
                    };
                    let ready: String = self.raw.drain(..self.raw.len() - kept).collect();
                    if !in_code {
                        self.text.push_str(&ready);
                    }
                    return;
                }
            }
        }
    }

    fn take_phrases(&mut self) -> Vec<String> {
        let mut phrases = Vec::new();
        while let Some(end) = phrase_end(&self.text) {
            let phrase: String = self.text.drain(..end).collect();
            phrases.extend(clean(&phrase));
        }
        phrases
    }
}

/// Byte index just past the first complete phrase.
fn phrase_end(text: &str) -> Option<usize> {
    let mut chars = text.char_indices().peekable();
    let mut count = 0;
    let mut last_space = None;
    while let Some((at, c)) = chars.next() {
        count += 1;
        let after = at + c.len_utf8();
        if c == '\n' {
            return Some(after);
        }
        if matches!(c, '。' | '！' | '？') {
            return Some(after);
        }
        let followed_by_space = chars.peek().is_some_and(|(_, next)| next.is_whitespace());
        if matches!(c, '.' | '!' | '?' | '…')
            && followed_by_space
            && count >= MIN_PHRASE_CHARS
            && !(c == '.' && ends_with_abbreviation(&text[..at]))
        {
            return Some(after);
        }
        if c.is_whitespace() {
            last_space = Some(after);
        }
        if count >= MAX_PHRASE_CHARS {
            return Some(last_space.unwrap_or(after));
        }
    }
    None
}

fn ends_with_abbreviation(before: &str) -> bool {
    let word = before
        .rsplit(char::is_whitespace)
        .next()
        .unwrap_or_default()
        .trim_start_matches(|c: char| !c.is_alphanumeric())
        .to_lowercase();
    // Single letters are initials ("J. Smith") and digits are list numbers.
    word.chars().count() == 1 || ABBREVIATIONS.contains(&word.as_str())
}

fn is_unspeakable(c: char) -> bool {
    matches!(c, '*' | '`' | '#' | '|' | '~' | '\u{200d}' | '\u{fe0f}')
        || matches!(c as u32, 0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xE0020..=0xE007F)
}

/// Remove markup from one phrase; `None` when nothing pronounceable remains.
pub fn clean(phrase: &str) -> Option<String> {
    let linked = replace_links(phrase);
    let mut words = Vec::new();
    for word in linked.split_whitespace() {
        let bare = word.trim_start_matches(['(', '<', '[']);
        if bare.starts_with("http://") || bare.starts_with("https://") || bare.starts_with("www.") {
            words.push("a link".to_string());
            continue;
        }
        let word: String = word.chars().filter(|c| !is_unspeakable(*c)).collect();
        let word = word.trim_matches('_').trim_start_matches('>');
        if !word.is_empty() && word != "-" && word != "•" {
            words.push(word.to_string());
        }
    }
    let text = words.join(" ");
    text.chars().any(char::is_alphanumeric).then_some(text)
}

/// `[label](target)` is read as its label.
fn replace_links(text: &str) -> String {
    let mut output = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let (before, tail) = rest.split_at(open);
        output.push_str(before);
        let link = tail.find("](").and_then(|middle| {
            tail[middle..]
                .find(')')
                .map(|close| (&tail[1..middle], middle + close + 1))
        });
        match link {
            Some((label, end)) => {
                output.push_str(label);
                rest = &tail[end..];
            }
            None => {
                output.push('[');
                rest = &tail[1..];
            }
        }
    }
    output.push_str(rest);
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speak(tokens: &[&str]) -> Vec<String> {
        let mut splitter = PhraseSplitter::default();
        let mut phrases: Vec<String> = tokens.iter().flat_map(|t| splitter.push(t)).collect();
        phrases.extend(splitter.finish());
        phrases
    }

    #[test]
    fn phrases_are_released_before_the_reply_ends() {
        let mut splitter = PhraseSplitter::default();
        assert!(splitter.push("Good evening to you").is_empty());
        assert_eq!(splitter.push(". How"), ["Good evening to you."]);
        assert_eq!(splitter.finish(), ["How"]);
    }

    #[test]
    fn abbreviations_decimals_and_initials_do_not_split() {
        assert_eq!(
            speak(&["I will meet Dr. Perera at 3.5 km. Then we can walk home."]),
            [
                "I will meet Dr. Perera at 3.5 km.",
                "Then we can walk home."
            ]
        );
    }

    #[test]
    fn code_split_across_tokens_is_never_spoken() {
        let phrases = speak(&[
            "Try this:\n`",
            "``rust\nfn main() {}\n``",
            "`\nIt prints nothing.",
        ]);
        assert_eq!(phrases, ["Try this:", "It prints nothing."]);
        assert_eq!(speak(&["Look ```unfinished code"]), ["Look"]);
    }

    #[test]
    fn markup_links_and_emoji_are_cleaned() {
        assert_eq!(
            clean("**Hello** 😀 see [the guide](https://x.example/a) or https://y.example ok")
                .as_deref(),
            Some("Hello see the guide or a link ok")
        );
        assert_eq!(clean("--- 🎉 ***"), None);
        assert_eq!(clean("array[0] stays").as_deref(), Some("array[0] stays"));
    }

    #[test]
    fn long_text_without_punctuation_is_still_released() {
        let phrases = speak(&[&"word ".repeat(200)]);
        assert!(phrases.len() > 3);
        assert!(phrases
            .iter()
            .all(|p| p.chars().count() <= MAX_PHRASE_CHARS));
    }
}

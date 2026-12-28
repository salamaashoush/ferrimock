//! The automaton of a pattern accepts the words that the engine matches.
//!
//! The verifier reasons about automata and the runtime runs regexes and globs.
//! Every proof about routing assumes that the two agree.
#![no_main]

use ferrimock_verify::Sfa;
use libfuzzer_sys::fuzz_target;

const STATES: usize = 512;
/// Words asked of the model for each language.
const WORDS: usize = 16;
const LONGEST: usize = 96;

/// Text that patterns and words share, so that they meet: line ends, what `\w`
/// and `(?i)` treat in a way of their own, and what a URL gives a meaning.
const LETTERS: [&str; 20] = [
    "a",
    "b",
    "A",
    "7",
    "/",
    ".",
    "-",
    "_",
    " ",
    "\n",
    "\r",
    "\r\n",
    "?",
    "%",
    "\0",
    "\u{e4}",
    "\u{212a}",
    "\u{17f}",
    "\u{df}",
    "\u{1f600}",
];
const ATOMS: [&str; 26] = [
    ".",
    "^",
    "$",
    r"\A",
    r"\z",
    "",
    r"\d",
    r"\s",
    r"\S",
    "[^/]",
    "[a-b]",
    "[^a]",
    r"[^\n]",
    r"[\r\n]",
    "[[:alpha:]]",
    "[a-z&&[^b]]",
    r"\b",
    r"\B",
    r"\w",
    r"\W",
    r"\p{Lu}",
    r"(?m:^)",
    r"(?m:$)",
    r"(?mR:^)",
    r"(?mR:$)",
    r"(?s:.)",
];
const REPEATS: [&str; 9] = ["*", "+", "?", "{2}", "{0,2}", "{1,}", "*?", "+?", "{0}"];
const FLAGS: [&str; 8] = ["i", "s", "m", "x", "-u", "i-u", "R", "mR"];
const GLOBS: [&str; 14] = [
    "*", "**", "?", "[ab]", "[!a]", "{a,b}", "{a,}", "**/", "/**", "/**/", "[a-c]", r"\*", "..",
    "[/]",
];

/// Runs the bytes as a program that puts a pattern together on a stack. Every
/// program is a valid one, so each mutation is another pattern.
fn pattern(program: &[u8]) -> Option<String> {
    let pick = |from: &[&'static str], n: u8| from[usize::from(n) % from.len()];
    let mut stack: Vec<String> = Vec::new();
    for &step in program {
        let n = step >> 3;
        let made = match step & 7 {
            0 | 1 => regex::escape(pick(&LETTERS, n)),
            2 => pick(&ATOMS, n).to_string(),
            3 => {
                let (b, a) = (stack.pop()?, stack.pop().unwrap_or_default());
                format!("{a}{b}")
            }
            4 => {
                let (b, a) = (stack.pop()?, stack.pop().unwrap_or_default());
                format!("(?:{a}|{b})")
            }
            5 => format!("(?:{}){}", stack.pop()?, pick(&REPEATS, n)),
            6 => format!("(?{}:{})", pick(&FLAGS, n), stack.pop()?),
            _ => match n % 3 {
                0 => format!("({})", stack.pop()?),
                1 => format!("^{}", stack.pop()?),
                _ => format!("{}$", stack.pop()?),
            },
        };
        if made.len() > LONGEST {
            return None;
        }
        stack.push(made);
    }
    let whole = stack.concat();
    (whole.len() <= LONGEST).then_some(whole)
}

/// Random words seldom hit the one that is wrong. The model knows better ones:
/// some for each way through the automaton, and through that of all other words.
fn compare(what: &str, model: &Sfa, runtime: impl Fn(&str) -> bool) {
    for word in model.sample_words(WORDS) {
        assert!(
            runtime(&word),
            "{what} does not match {word:?}, which the model accepts"
        );
    }
    let Ok(others) = model.complement(STATES) else {
        return;
    };
    for word in others.sample_words(WORDS) {
        assert!(
            !runtime(&word),
            "{what} matches {word:?}, which the model rejects"
        );
    }
}

fuzz_target!(|data: &[u8]| {
    if data.len() > 48 {
        return;
    }
    let half = data.len() / 2;
    let compiled = [&data[..half], &data[half..]].map(|program| {
        let text = pattern(program)?;
        let runtime = regex::RegexBuilder::new(&text)
            .size_limit(1 << 20)
            .build()
            .ok()?;
        let model = Sfa::from_regex(&text, STATES).ok()?;
        compare(&format!("regex {text:?}"), &model, |word| {
            runtime.is_match(word)
        });
        Some((text, runtime, model))
    });
    if let [Some((first, in_a, a)), Some((second, in_b, b))] = &compiled {
        if let Ok(both) = a.intersect(b, STATES) {
            compare(&format!("{first:?} and {second:?}"), &both, |w| {
                in_a.is_match(w) && in_b.is_match(w)
            });
        }
        if let Ok(only) = a.difference(b, STATES) {
            compare(&format!("{first:?} without {second:?}"), &only, |w| {
                in_a.is_match(w) && !in_b.is_match(w)
            });
        }
    }

    let glob: String = data
        .iter()
        .take(10)
        .map(|&n| {
            let n = usize::from(n);
            if n % 2 == 0 {
                LETTERS[n / 2 % LETTERS.len()]
            } else {
                GLOBS[n / 2 % GLOBS.len()]
            }
        })
        .collect();
    if let (Ok(runtime), Ok(model)) = (globset::Glob::new(&glob), Sfa::from_glob(&glob, STATES)) {
        let runtime = runtime.compile_matcher();
        compare(&format!("glob {glob:?}"), &model, |word| {
            runtime.is_match(word)
        });
    }
});

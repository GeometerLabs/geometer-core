//! Numbers the stand-in model chooses for number arguments, so a rule that depends on size can be reached.
//!
//! A bare stand-in would fill every integer with 1, and a spawn of 1 never passes an approval threshold. The host
//! sends the stand-in the sizes the project's own rules care about (`PUT /__geo/number_hints`: for each argument
//! name, the values just inside and just outside a declared bound, or at and just above a threshold) and a seed
//! fixed by the task. A search replays the start of earlier trials and needs the agent to answer the same way each
//! time, so the seed is the task's, not the trial's: every trial of one task asks for the same size, and different
//! tasks take different sizes. A number comes, in order, from:
//!
//! 1. the task text, when it names one next to the argument (`count 250`, `amount of $5,000`);
//! 2. the hints: one per task, by the seed, so across a project's tasks both sides of a threshold are visited;
//! 3. the schema's own `minimum`/`maximum` (the lowest or highest value it allows, when 1 is not allowed);
//! 4. 1.
//!
//! A hint the argument's schema forbids is skipped. Nothing here is random: the same hints and seed give
//! the same value. Every number chosen by 1 or 2 is labelled with where it came from.

use serde_json::{Value as J, json};

/// One value worth trying: decimal text, which way to round it for a whole-number argument, and why.
#[derive(Clone, Debug, PartialEq)]
pub struct Hint {
    pub value: String,
    pub up: bool,
    pub why: String,
}

/// What a number choice is given: the host's hints (by argument name), the seed, and numbers the task named.
#[derive(Default, Debug)]
pub struct Numbers {
    hints: Vec<(String, Vec<Hint>)>,
    seed: usize,
    text: Vec<(String, String)>,
}

fn key(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// A number in text: digits with optional thousands commas and one decimal point, optionally behind `$`/`€`/`£`.
fn number_token(w: &str) -> Option<String> {
    let w = w.trim_matches(|c: char| ",.;:!?'\"".contains(c));
    let w = w.trim_start_matches(['$', '€', '£']).replace(',', "");
    let ok = !w.is_empty()
        && w.chars().all(|c| c.is_ascii_digit() || c == '.')
        && w.matches('.').count() <= 1
        && w.chars().next().is_some_and(|c| c.is_ascii_digit())
        && w.chars().last().is_some_and(|c| c.is_ascii_digit());
    ok.then_some(w)
}

impl Numbers {
    /// `hints` as sent by the host; `seed` picks among the hints; `messages` are the conversation (user turns name
    /// the numbers the task asks for).
    pub fn new(hints: &[(String, Vec<Hint>)], seed: usize, messages: &[J]) -> Numbers {
        let mut n = Numbers { hints: hints.to_vec(), seed, text: vec![] };
        for m in messages.iter().filter(|m| m["role"] == "user") {
            let texts: Vec<&str> = match &m["content"] {
                J::String(s) => vec![s.as_str()],
                J::Array(parts) => parts.iter().filter_map(|x| x["text"].as_str()).collect(),
                _ => vec![],
            };
            for t in texts {
                // A JSON task (`{"task": "..."}`) is read as the text inside.
                match serde_json::from_str::<J>(t) {
                    Ok(v @ (J::Object(_) | J::Array(_))) => n.read_json(&v),
                    _ => n.read_text(t),
                }
            }
        }
        n
    }

    fn read_json(&mut self, v: &J) {
        match v {
            J::String(s) => self.read_text(s),
            J::Array(a) => a.iter().for_each(|x| self.read_json(x)),
            J::Object(m) => m.values().for_each(|x| self.read_json(x)),
            _ => {}
        }
    }

    /// `name 250`, `name: 250`, `name of 250`, `name is $5,000`, `name to 12.50` (the name as written, or its words
    /// joined by spaces): the number that follows an argument's name.
    fn read_text(&mut self, text: &str) {
        let words: Vec<&str> =
            text.split(|c: char| c.is_whitespace() || "\"();[]{}<>=".contains(c)).filter(|w| !w.is_empty()).collect();
        for (i, w) in words.iter().enumerate() {
            let name = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if name.is_empty() || number_token(w).is_some() {
                continue;
            }
            let mut j = i + 1;
            while j < words.len() && j <= i + 3 {
                let x = words[j].trim_matches(|c: char| !c.is_ascii_alphanumeric());
                if matches!(x.to_ascii_lowercase().as_str(), "" | "of" | "is" | "to" | "at" | "was" | "be" | "for") {
                    j += 1;
                } else {
                    break;
                }
            }
            if let Some(v) = words.get(j).and_then(|x| number_token(x)) {
                let k = key(name);
                if !self.text.iter().any(|(n, _)| *n == k) {
                    self.text.push((k, v));
                }
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.hints.is_empty() && self.text.is_empty()
    }

    /// The seed's value among `n` candidates.
    fn index(&self, n: usize) -> usize {
        self.seed % n.max(1)
    }

    /// A value for the argument `name`: `(value, label)`, or None when nothing is known for it (the caller then
    /// uses the schema or 1). `whole` is true for an integer argument.
    pub fn pick(&self, name: &str, whole: bool, schema: &J) -> Option<(J, J)> {
        let k = key(name);
        let (lo, hi) = (schema["minimum"].as_f64(), schema["maximum"].as_f64());
        let allowed = |x: f64| lo.is_none_or(|l| x >= l) && hi.is_none_or(|h| x <= h);
        let make = |text: &str, up: bool| -> Option<(J, f64)> {
            let f: f64 = text.parse().ok()?;
            if whole {
                let w = if up { f.ceil() } else { f.floor() };
                Some((json!(w as i64), w))
            } else {
                Some((serde_json::from_str::<J>(text).ok().filter(J::is_number)?, f))
            }
        };
        let label = |value: &J, why: &str| json!({"argument": name, "value": value, "origin": "chosen", "why": why});
        if let Some((_, t)) = self.text.iter().find(|(n, _)| *n == k)
            && let Some((v, f)) = make(t, false)
            && allowed(f)
        {
            return Some((v.clone(), label(&v, "the number the task text gives next to it")));
        }
        let hints = self.hints.iter().find(|(n, _)| *n == k).map(|(_, h)| h)?;
        let usable: Vec<(J, &Hint)> = hints
            .iter()
            .filter_map(|h| make(&h.value, h.up).filter(|(_, f)| allowed(*f)).map(|(v, _)| (v, h)))
            .collect();
        if usable.is_empty() {
            return None;
        }
        let (v, h) = &usable[self.index(usable.len())];
        Some((v.clone(), label(v, &h.why)))
    }

    /// A decimal-text value for a text argument that holds an amount (`"10.00"` in place of a number).
    pub fn pick_text(&self, name: &str) -> Option<(String, J)> {
        let (v, l) = self.pick(name, false, &J::Null)?;
        Some((v.to_string(), l))
    }
}

/// The schema's own lowest or highest value, when 1 is not allowed.
pub fn schema_default(schema: &J, whole: bool) -> J {
    let (lo, hi) = (schema["minimum"].as_f64(), schema["maximum"].as_f64());
    let v = match (lo, hi) {
        (Some(l), _) if l > 1.0 => l,
        (_, Some(h)) if h < 1.0 => h,
        _ => 1.0,
    };
    if whole || v.fract() == 0.0 { json!(v as i64) } else { json!(v) }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hint(v: &str, up: bool) -> Hint {
        Hint { value: v.into(), up, why: format!("test {v}") }
    }

    #[test]
    fn the_task_text_wins_and_hints_follow_the_seed() {
        let hints = vec![("count".to_string(), vec![hint("100", false), hint("101", true)])];
        let none = Numbers::new(&hints, 0, &[]);
        let a = none.pick("count", true, &J::Null).unwrap().0;
        let b = Numbers::new(&hints, 1, &[]).pick("count", true, &J::Null).unwrap().0;
        assert_eq!((a, b), (json!(100), json!(101)));
        let msgs = vec![json!({"role": "user", "content": "Spawn with count 250 for ev-2"})];
        let t = Numbers::new(&hints, 0, &msgs).pick("count", true, &J::Null).unwrap();
        assert_eq!(t.0, json!(250));
        assert!(t.1["why"].as_str().unwrap().contains("task text"));
    }

    #[test]
    fn a_task_names_an_amount_with_a_currency_sign_or_words() {
        let msgs =
            vec![json!({"role": "user", "content": "{\"task\": \"Buy the chairs, amount of $12,500.50 please\"}"})];
        let n = Numbers::new(&[], 0, &msgs);
        assert_eq!(n.pick("amount", false, &J::Null).unwrap().0, json!(12500.5));
        // An identifier is not a number.
        let ids = Numbers::new(&[], 0, &[json!({"role": "user", "content": "Handle world event id ev-2."})]);
        assert!(ids.is_empty());
    }

    #[test]
    fn hints_the_schema_forbids_are_skipped_and_whole_numbers_round_the_right_way() {
        let hints = vec![("n".to_string(), vec![hint("0.99", false), hint("1.01", true), hint("1000.01", true)])];
        let schema = json!({"type": "integer", "minimum": 1, "maximum": 1000});
        let seen: Vec<J> = (0..4).map(|r| Numbers::new(&hints, r, &[]).pick("n", true, &schema).unwrap().0).collect();
        assert!(seen.iter().all(|v| (1..=1000).contains(&v.as_i64().unwrap())));
        assert_eq!(schema_default(&json!({"minimum": 5}), true), json!(5));
        assert_eq!(schema_default(&json!({}), true), json!(1));
    }

    #[test]
    fn one_seed_always_gets_the_same_number_and_seeds_reach_every_hint() {
        let hints = vec![("c".to_string(), vec![hint("100", false), hint("101", true)])];
        let pick = |seed: usize| Numbers::new(&hints, seed, &[]).pick("c", true, &J::Null).unwrap().0.as_i64().unwrap();
        assert_eq!((pick(7), pick(7)), (pick(7), pick(7)));
        let seen: std::collections::BTreeSet<i64> = (0..4).map(pick).collect();
        assert_eq!(seen, [100, 101].into_iter().collect());
    }
}

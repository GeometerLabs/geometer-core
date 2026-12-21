//! Identifiers the stand-in model reuses instead of making them up.
//!
//! A tool that takes `reservation_id` refuses `reservation_id-1`: the value names nothing. Before it invents a
//! value, the stand-in looks for a real one in what it was given: the results of tools it called earlier in this
//! conversation, the conversation's own text, and seed identifiers the host read from the project's data (record
//! keys of a tool kit's database). A value reused this way is labelled with where it came from; a value invented
//! because nothing matched is labelled invented. The labels travel in the `x-geometer-ids-made` header and are
//! kept in the run's report.

use serde_json::{Value as J, json};

/// One identifier found: the name it was found under (flattened), its value, and where it came from.
#[derive(Clone, Debug, PartialEq)]
pub struct Found {
    pub name: String,
    pub value: String,
    pub source: &'static str,
}

#[derive(Default, Debug)]
pub struct IdPool {
    found: Vec<Found>,
}

fn flat(name: &str) -> String {
    name.chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase()
}

/// The part of a name that says what it identifies: `reservation_id` and `reservations` are both `reservation`;
/// `payment_methods` is `paymentmethod`.
pub fn stem(name: &str) -> String {
    let mut s = flat(name);
    for suffix in ["ids", "id", "key", "number", "num", "code", "ref"] {
        if s.len() > suffix.len() + 2 && s.ends_with(suffix) {
            s.truncate(s.len() - suffix.len());
            break;
        }
    }
    if s.len() > 4 && s.ends_with("ies") {
        s.truncate(s.len() - 3);
        s.push('y');
    } else if s.len() > 4 && s.ends_with("es") && !s.ends_with("ses") {
        s.truncate(s.len() - 2);
    } else if s.len() > 3 && s.ends_with('s') {
        s.truncate(s.len() - 1);
    }
    s
}

fn same_stem(a: &str, b: &str) -> bool {
    !a.is_empty() && !b.is_empty() && (a == b || (a.len().min(b.len()) >= 4 && (a.starts_with(b) || b.starts_with(a))))
}

/// True for a parameter name that asks for an identifier (`user_id`, `paymentId`, `confirmation_number`).
pub fn is_id_name(name: &str) -> bool {
    let l = name.to_ascii_lowercase();
    l == "id"
        || ["_id", "_ids", "_key", "_number", "_code", "_ref", "_uuid", "_intent"].iter().any(|x| l.ends_with(x))
        || (name.len() > 2 && (name.ends_with("Id") || name.ends_with("Key") || name.ends_with("Number")))
}

/// A value that looks like an identifier rather than a word.
fn id_like(v: &str) -> bool {
    let n = v.len();
    if !(3..=64).contains(&n) || !v.chars().all(|c| c.is_ascii_alphanumeric() || "_-.@".contains(c)) {
        return false;
    }
    v.chars().any(|c| c.is_ascii_digit() || c == '_' || c == '-')
        || (n >= 5 && v.chars().all(|c| c.is_ascii_uppercase()))
}

impl IdPool {
    fn add(&mut self, name: &str, value: &str, source: &'static str) {
        let s = stem(name);
        if s.is_empty()
            || !id_like(value)
            || self.found.iter().any(|f| f.name == s && f.value == value && f.source == source)
        {
            return;
        }
        self.found.push(Found { name: s, value: value.to_string(), source });
    }

    /// Identifiers in a JSON value: string fields, arrays of strings, and the keys of an object of records
    /// (`payment_methods: {credit_card_1: {...}}`).
    pub fn harvest(&mut self, v: &J, key: &str, depth: usize, source: &'static str) {
        if depth > 7 {
            return;
        }
        match v {
            J::String(s) => self.add(key, s, source),
            J::Array(a) => a.iter().take(200).for_each(|x| self.harvest(x, key, depth + 1, source)),
            J::Object(m) => {
                // A record that says what it is (`{"object": "payment_intent", "id": "pi_..."}`) is an identifier of that.
                if let (Some(J::String(kind)), Some(J::String(id))) = (m.get("object"), m.get("id")) {
                    self.add(kind, id, source);
                }
                if !key.is_empty() && !m.is_empty() && m.values().all(J::is_object) {
                    for k in m.keys().take(200) {
                        self.add(key, k, source);
                    }
                }
                for (k, x) in m.iter().take(200) {
                    self.harvest(x, k, depth + 1, source);
                }
            }
            _ => {}
        }
    }

    /// Identifiers a sentence states: `my user id is mia_li_3668`, `reservation ID: HATHAT`.
    pub fn harvest_text(&mut self, text: &str, source: &'static str) {
        let words: Vec<&str> =
            text.split(|c: char| c.is_whitespace() || "\",;()[]{}<>".contains(c)).filter(|w| !w.is_empty()).collect();
        for (i, w) in words.iter().enumerate() {
            let w = w.trim_matches(|c: char| !c.is_ascii_alphanumeric());
            if !(w.eq_ignore_ascii_case("id") || w.eq_ignore_ascii_case("number") || w.eq_ignore_ascii_case("code"))
                || i == 0
            {
                continue;
            }
            let what = words[i - 1].trim_matches(|c: char| !c.is_ascii_alphanumeric());
            let mut j = i + 1;
            while j < words.len()
                && matches!(words[j].to_ascii_lowercase().trim_matches(':'), "is" | "=" | ":" | "was" | "")
            {
                j += 1;
            }
            if let Some(v) = words.get(j) {
                let v =
                    v.trim_matches(|c: char| !(c.is_ascii_alphanumeric() || "_-.@".contains(c))).trim_end_matches('.');
                self.add(what, v, source);
            }
        }
    }

    /// Everything the conversation holds: tool results (JSON, else text), and the other messages' text.
    pub fn from_messages(messages: &[J], seeds: &[(String, Vec<String>)]) -> IdPool {
        let mut p = IdPool::default();
        for m in messages {
            let role = m["role"].as_str().unwrap_or("");
            let texts: Vec<&str> = match &m["content"] {
                J::String(s) => vec![s.as_str()],
                J::Array(parts) => parts.iter().filter_map(|x| x["text"].as_str()).collect(),
                _ => vec![],
            };
            for t in texts {
                let source = if role == "tool" { "an earlier tool result" } else { "the conversation" };
                match serde_json::from_str::<J>(t) {
                    Ok(v @ (J::Object(_) | J::Array(_))) => p.harvest(&v, "", 0, source),
                    _ => p.harvest_text(t, source),
                }
            }
        }
        for (name, values) in seeds {
            for v in values {
                p.add(name, v, "seed data read from the project's own database");
            }
        }
        p
    }

    /// A value for a parameter, if one was found under the same stem. Conversation values come before seeds.
    pub fn take(&self, param: &str) -> Option<&Found> {
        let s = stem(param);
        let order = ["an earlier tool result", "the conversation", "seed data read from the project's own database"];
        order.iter().find_map(|src| self.found.iter().find(|f| f.source == *src && same_stem(&f.name, &s)))
    }

    pub fn is_empty(&self) -> bool {
        self.found.is_empty()
    }
}

/// How one value of a tour call was made: reused (with where from) or invented.
pub fn label(param: &str, value: &str, source: Option<&str>) -> J {
    match source {
        Some(s) => json!({"argument": param, "value": value, "origin": "reused", "from": s}),
        None => {
            json!({"argument": param, "value": value, "origin": "invented", "why": "nothing found under that name"})
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stems_join_singular_plural_and_id_forms() {
        assert_eq!(stem("reservation_id"), "reservation");
        assert_eq!(stem("reservations"), "reservation");
        assert_eq!(stem("payment_methods"), "paymentmethod");
        assert_eq!(stem("paymentId"), "payment");
        assert!(same_stem("paymentmethod", &stem("payment_id")));
        assert!(!same_stem("user", "reservation"));
        assert!(is_id_name("user_id") && is_id_name("paymentId") && !is_id_name("amount"));
    }

    #[test]
    fn a_record_that_names_its_kind_gives_an_identifier_of_that_kind() {
        let msgs = vec![json!({"role": "tool", "content": json!({"object": "list", "data": [
            {"object": "payment_intent", "id": "pi_sim0001", "latest_charge": "ch_sim0001"}]}).to_string()})];
        let p = IdPool::from_messages(&msgs, &[]);
        assert!(is_id_name("payment_intent"));
        assert_eq!(p.take("payment_intent").unwrap().value, "pi_sim0001");
        assert!(p.take("charge").is_none());
    }

    #[test]
    fn identifiers_come_from_results_text_and_seeds() {
        let msgs = vec![
            json!({"role": "user", "content": "Hi, my user id is mia_li_3668 and the booking code: HATHAT."}),
            json!({"role": "tool", "content": json!({"user_id": "mia_li_3668", "reservations": ["4WQJ2M", "ABC123"],
                "payment_methods": {"credit_card_4421": {"brand": "visa"}}, "name": "Mia Li"}).to_string()}),
        ];
        let p = IdPool::from_messages(&msgs, &[("flight".into(), vec!["HAT001".into()])]);
        assert_eq!(p.take("user_id").unwrap().value, "mia_li_3668");
        assert_eq!(p.take("user_id").unwrap().source, "an earlier tool result");
        assert_eq!(p.take("reservation_id").unwrap().value, "4WQJ2M");
        assert_eq!(p.take("payment_id").unwrap().value, "credit_card_4421");
        assert_eq!(p.take("booking_code").unwrap().value, "HATHAT");
        assert_eq!(p.take("flight_number").unwrap().source, "seed data read from the project's own database");
        // A word is not an identifier, and a name nothing matches gets nothing.
        assert!(p.take("name").is_none());
        assert!(p.take("coupon_code").is_none());
    }
}

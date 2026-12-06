//! Phone numbers matched however they're written: "+1 (555) 010-0001", "5550100001" and
//! "tel:+15550100001" are one number. Digits only are compared; two numbers of 7 digits or more
//! match when their last digits agree, as many as the shorter has, up to 10 (so a number with
//! and without its country code match, as Android's loose match does); shorter ones (service
//! codes) must be the same.

/// the digits of a number, a leading + kept
pub fn digits(n: &str) -> String {
    let n = n.trim().trim_start_matches("tel:").trim_start_matches("sip:");
    let n = n.split(['@', ';']).next().unwrap_or("");
    let plus = n.trim_start().starts_with('+');
    let d: String = n.chars().filter(|c| c.is_ascii_digit()).collect();
    if plus { format!("+{d}") } else { d }
}

/// the same number?
pub fn same(a: &str, b: &str) -> bool {
    let (a, b) = (digits(a), digits(b));
    let (a, b) = (a.trim_start_matches('+'), b.trim_start_matches('+'));
    if a.is_empty() || b.is_empty() {
        return false;
    }
    let n = a.len().min(b.len());
    if n < 7 {
        return a == b;
    }
    let n = n.min(10);
    a[a.len() - n..] == b[b.len() - n..]
}

/// the key a number is indexed by: its last 7 digits (all of a shorter one)
pub fn key(n: &str) -> String {
    let d = digits(n);
    let d = d.trim_start_matches('+');
    d[d.len().saturating_sub(7)..].to_string()
}

/// a number as it's shown: North American numbers grouped, others as written
pub fn pretty(n: &str) -> String {
    let d = digits(n);
    let raw = d.trim_start_matches('+');
    let nanp = |x: &str| format!("({}) {}-{}", &x[..3], &x[3..6], &x[6..]);
    if d.starts_with("+1") && raw.len() == 11 {
        return format!("+1 {}", nanp(&raw[1..]));
    }
    if !d.starts_with('+') && raw.len() == 10 && n.chars().all(|c| c.is_ascii_digit()) {
        return nanp(raw);
    }
    if !d.starts_with('+') && raw.len() == 11 && raw.starts_with('1') && n.chars().all(|c| c.is_ascii_digit()) {
        return format!("1 {}", nanp(&raw[1..]));
    }
    n.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matching() {
        assert!(same("+1 (555) 010-0001", "5550100001"));
        assert!(same("tel:+15550100001", "+1-555-010-0001"));
        assert!(same("010-0001", "+1 555 010 0001")); // 7 digits: local
        assert!(!same("+1 555 010 0001", "+1 555 010 0002"));
        assert!(same("611", "611"));
        assert!(!same("611", "1611"));
        assert!(!same("", ""));
        assert_eq!(key("+1 (555) 010-0001"), "0100001");
        assert_eq!(key("611"), "611");
        assert_eq!(digits("sip:+15550100001@ims.example;user=phone"), "+15550100001");
    }

    #[test]
    fn shown() {
        assert_eq!(pretty("+15550100001"), "+1 (555) 010-0001");
        assert_eq!(pretty("5550100001"), "(555) 010-0001");
        assert_eq!(pretty("+44 20 7946 0001"), "+44 20 7946 0001");
        assert_eq!(pretty("*86"), "*86");
    }
}

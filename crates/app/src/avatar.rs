use rune::{Color, El, TextStyle, el, text};

const PALETTES: [(u32, u32); 8] = [
    (0x35588e, 0x22355f),
    (0x28716c, 0x184849),
    (0x685391, 0x44325f),
    (0x8c4d66, 0x5e304c),
    (0x8c5338, 0x593427),
    (0x546936, 0x374829),
    (0x2d6684, 0x1d405c),
    (0x864858, 0x562e38),
];

pub(crate) fn view(id: &str, senders: &str, compact: bool) -> El {
    let (identity, initials) = monogram(senders);
    let hash = identity
        .chars()
        .flat_map(char::to_lowercase)
        .fold(0x811c9dc5u32, |hash, c| {
            (hash ^ u32::from(c)).wrapping_mul(0x01000193)
        });
    let color_index = (hash >> 29) as usize;
    let (top, bottom) = PALETTES[color_index];
    let size = if compact { 26. } else { 30. };
    el().key(format!("initial-{id}"))
        .size(size, size)
        .radius(size / 2.)
        .gradient(Color::srgb(top), Color::srgb(bottom))
        .border(1., Color::WHITE.alpha(0.12))
        .center()
        .child(
            el().absolute(size * 0.54, size * 0.13)
                .size(size * 0.28, size * 0.28)
                .radius(size * 0.14)
                .fill(Color::WHITE.alpha(0.11)),
        )
        .child(
            text(initials)
                .key(format!("sender-monogram-{id}"))
                .font(TextStyle::new(if compact { 11. } else { 12. }, 700.))
                .color(Color::WHITE),
        )
}

fn monogram(senders: &str) -> (&str, String) {
    // The summary joins display names in conversation order.
    let first = senders.split(", ").next().unwrap_or("").trim();
    let name = first.split_once(" (").map_or(first, |(name, _)| name);
    if let Some((local, domain)) = name.split_once('@')
        && !local.contains(char::is_whitespace)
    {
        let local = local.split('+').next().unwrap_or(local);
        let role = [
            "contact",
            "hello",
            "info",
            "no-reply",
            "noreply",
            "notifications",
            "orders",
            "service",
            "support",
        ];
        let source = if role.iter().any(|r| local.eq_ignore_ascii_case(r)) {
            domain
                .trim_start_matches("www.")
                .split('.')
                .next()
                .unwrap_or(domain)
        } else {
            local
        };
        return (name, letters(source));
    }
    (name, letters(name))
}

fn letters(name: &str) -> String {
    let mut words = name
        .split(|c: char| !c.is_alphanumeric())
        .filter_map(|word| word.chars().next()?.to_uppercase().next());
    let Some(first) = words.next() else {
        return "?".into();
    };
    let mut result = String::from(first);
    result.extend(words.next_back());
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_the_first_sender_and_handles_display_names_and_addresses() {
        assert_eq!(monogram("Ada Lovelace, Me").1, "AL");
        assert_eq!(monogram("Élodie Martin (Team)").1, "ÉM");
        assert_eq!(monogram("info@acme.example").1, "A");
        assert_eq!(monogram("jane.doe+mail@example.com").1, "JD");
        assert_eq!(monogram("李").1, "李");
        assert_eq!(monogram(",,,").1, "?");
    }
}

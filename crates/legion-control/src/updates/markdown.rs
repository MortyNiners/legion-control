//! The notes of a release, written in GitHub's Markdown, as plain text that reads well in a label:
//! headings without their `#`, lists with bullets, links as their text, without the marks of bold,
//! italics and code. What is left of the rest is shown as it is; nothing in it is markup.

/// Plain text of `markdown`, with at most one empty line in a row and none at the ends.
pub fn to_text(markdown: &str) -> String {
    let markdown = markdown.replace("\r\n", "\n").replace('\r', "\n");
    let markdown = without_comments(&markdown);
    let mut lines: Vec<String> = Vec::new();
    let mut fence: Option<&str> = None;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if let Some(mark) = fence {
            if trimmed.starts_with(mark) {
                fence = None;
            } else {
                lines.push(line.trim_end().to_owned());
            }
            continue;
        }
        if let Some(mark) = ["```", "~~~"].into_iter().find(|m| trimmed.starts_with(m)) {
            fence = Some(mark);
            continue;
        }
        lines.push(block(line));
    }
    let mut out = String::new();
    let mut empty = 0;
    for line in lines {
        if line.trim().is_empty() {
            empty += 1;
            continue;
        }
        if !out.is_empty() {
            out.push_str(if empty > 0 { "\n\n" } else { "\n" });
        }
        empty = 0;
        out.push_str(line.trim_end());
    }
    out
}

/// `<!-- … -->` goes, also over several lines.
fn without_comments(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("<!--") {
        out.push_str(&rest[..start]);
        match rest[start..].find("-->") {
            Some(end) => rest = &rest[start + end + 3..],
            None => {
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// One line outside a code block.
fn block(line: &str) -> String {
    let indent = line.len() - line.trim_start().len();
    let trimmed = line.trim();
    // A rule: `---`, `***`, `___`.
    let rule = trimmed.len() >= 3
        && ['-', '*', '_']
            .iter()
            .any(|c| trimmed.chars().all(|x| x == *c || x == ' '));
    if rule {
        return String::new();
    }
    // A heading.
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if (1..=6).contains(&hashes) {
        let rest = &trimmed[hashes..];
        if rest.is_empty() || rest.starts_with(' ') {
            return inline(rest.trim().trim_end_matches('#').trim());
        }
    }
    // A quote.
    if let Some(rest) = trimmed.strip_prefix('>') {
        return block(rest.trim_start());
    }
    // A list item, with its depth kept.
    let pad = " ".repeat(indent.min(8));
    for bullet in ["- ", "* ", "+ "] {
        if let Some(rest) = trimmed.strip_prefix(bullet) {
            let rest = rest
                .strip_prefix("[ ] ")
                .or_else(|| rest.strip_prefix("[x] "))
                .or_else(|| rest.strip_prefix("[X] "))
                .unwrap_or(rest);
            return format!("{pad}• {}", inline(rest.trim()));
        }
    }
    format!("{pad}{}", inline(trimmed))
}

/// How far a link's address, a reference or an `<https://…>` may reach: what goes on longer is no
/// link, and a line full of brackets costs no more than a few passes over it.
const MAX_REACH: usize = 512;

/// A piece of a line: text as it is shown, or a run of `*`, `_` or `~~` that may be a mark.
enum Piece {
    Text(String),
    Run {
        mark: char,
        /// What is left of it: marks that pair up with others go.
        len: usize,
    },
}

/// Links, images, emphasis and code within a line, as in GitHub's Markdown: a code span is shown
/// as it is, and `*`, `_` and `~~` go only where they open and close a pair; a lone one stays
/// (`2*3`, `~/.config`, `0.2.0~beta3`, `legion-control-*`).
fn inline(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let closing = brackets(&chars);
    let mut pieces: Vec<Piece> = Vec::new();
    // The runs that may still open a pair (indices into `pieces`), and for each mark how far down
    // a closer still looks for one (a closer that found none below makes the next look no lower).
    let mut openers: Vec<usize> = Vec::new();
    let mut floor = [0usize; 3];
    let mut i = 0;
    let push_text = |pieces: &mut Vec<Piece>, text: &str| match pieces.last_mut() {
        Some(Piece::Text(last)) => last.push_str(text),
        _ => pieces.push(Piece::Text(text.to_owned())),
    };
    while i < chars.len() {
        let c = chars[i];
        // `\*` is a star.
        if c == '\\' && chars.get(i + 1).is_some_and(|n| n.is_ascii_punctuation()) {
            push_text(&mut pieces, &chars[i + 1].to_string());
            i += 2;
            continue;
        }
        // `code`: as it is.
        if c == '`' {
            let run = chars[i..].iter().take_while(|x| **x == '`').count();
            match code_span(&chars, i, run) {
                Some((code, end)) => {
                    push_text(&mut pieces, &code);
                    i = end;
                }
                None => {
                    push_text(&mut pieces, &"`".repeat(run));
                    i += run;
                }
            }
            continue;
        }
        // `[text](url)` and `![alt](url)`: the text.
        let image = c == '!' && chars.get(i + 1) == Some(&'[');
        if c == '[' || image {
            let open = if image { i + 1 } else { i };
            if let Some((label, end)) = link(&chars, &closing, open) {
                push_text(&mut pieces, &inline(&label));
                i = end;
                continue;
            }
        }
        // `<https://…>`: the address.
        if c == '<'
            && let Some((address, end)) = autolink(&chars, i)
        {
            push_text(&mut pieces, &address);
            i = end;
            continue;
        }
        if matches!(c, '*' | '_' | '~') {
            let len = chars[i..].iter().take_while(|x| **x == c).count();
            let before = i.checked_sub(1).map(|j| chars[j]);
            let after = chars.get(i + len).copied();
            i += len;
            // Strikethrough is `~~`; any other run of `~` is text.
            if c == '~' && len != 2 {
                push_text(&mut pieces, &"~".repeat(len));
                continue;
            }
            let (opens, closes) = flanks(c, before, after);
            let kind = match c {
                '*' => 0,
                '_' => 1,
                _ => 2,
            };
            let mut left = len;
            if closes {
                left = close(&mut pieces, &mut openers, &mut floor[kind], c, len);
            }
            floor.iter_mut().for_each(|f| *f = (*f).min(openers.len()));
            if left > 0 {
                pieces.push(Piece::Run { mark: c, len: left });
                if opens {
                    openers.push(pieces.len() - 1);
                }
            }
            continue;
        }
        let start = i;
        while i < chars.len() && !matches!(chars[i], '\\' | '`' | '[' | '!' | '<' | '*' | '_' | '~')
        {
            i += 1;
        }
        if i == start {
            i += 1;
        }
        push_text(&mut pieces, &chars[start..i].iter().collect::<String>());
    }
    let mut out = String::with_capacity(text.len());
    for piece in pieces {
        match piece {
            Piece::Text(text) => out.push_str(&text),
            Piece::Run { mark, len, .. } => out.extend(std::iter::repeat_n(mark, len)),
        }
    }
    out
}

/// Whether a run of `mark` between `before` and `after` may open and close a pair (CommonMark's
/// flanking rules; the start and the end of the line count as spaces).
fn flanks(mark: char, before: Option<char>, after: Option<char>) -> (bool, bool) {
    let space = |x: Option<char>| x.is_none_or(char::is_whitespace);
    let punct = |x: Option<char>| {
        x.is_some_and(|c| c.is_ascii_punctuation() || (!c.is_alphanumeric() && !c.is_whitespace()))
    };
    let left = !space(after) && (!punct(after) || space(before) || punct(before));
    let right = !space(before) && (!punct(before) || space(after) || punct(after));
    if mark == '_' {
        // `snake_case` stays.
        (
            left && (!right || punct(before)),
            right && (!left || punct(after)),
        )
    } else {
        (left, right)
    }
}

/// A closing run of `len` marks: takes marks off the nearest openers of the same mark, down to
/// `floor`; the runs between a pair that found none are text. Returns what is left of it.
fn close(
    pieces: &mut [Piece],
    openers: &mut Vec<usize>,
    floor: &mut usize,
    mark: char,
    mut len: usize,
) -> usize {
    while len > 0 {
        let found = (*floor..openers.len()).rev().find(|&k| {
            matches!(pieces[openers[k]], Piece::Run { mark: m, len: l, .. } if m == mark && l > 0)
        });
        let Some(k) = found else {
            *floor = openers.len();
            break;
        };
        let Piece::Run { len: open_len, .. } = &mut pieces[openers[k]] else {
            unreachable!("openers are runs");
        };
        let used = if mark == '~' {
            2
        } else {
            len.min(*open_len).min(2)
        };
        *open_len -= used;
        len -= used;
        let spent = *open_len == 0;
        // The runs between the pair can't pair any more.
        openers.truncate(if spent { k } else { k + 1 });
    }
    len
}

/// Where each `[` of `chars` is closed, found in one pass (`\[` and `\]` don't count).
fn brackets(chars: &[char]) -> Vec<Option<usize>> {
    let mut closing = vec![None; chars.len()];
    let mut open: Vec<usize> = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        match chars[i] {
            '\\' => i += 1,
            '[' => open.push(i),
            ']' => {
                if let Some(start) = open.pop() {
                    closing[start] = Some(i);
                }
            }
            _ => {}
        }
        i += 1;
    }
    closing
}

/// The code of a span whose run of `run` backticks starts at `start`, and where it ends: up to
/// the next run of as many, with one space trimmed at both ends.
fn code_span(chars: &[char], start: usize, run: usize) -> Option<(String, usize)> {
    let mut j = start + run;
    while j < chars.len() {
        if chars[j] != '`' {
            j += 1;
            continue;
        }
        let other = chars[j..].iter().take_while(|x| **x == '`').count();
        if other == run {
            let code = &chars[start + run..j];
            let trim = code.len() >= 2
                && code[0] == ' '
                && code[code.len() - 1] == ' '
                && code.iter().any(|c| *c != ' ');
            let code = if trim { &code[1..code.len() - 1] } else { code };
            return Some((code.iter().collect(), j + other));
        }
        j += other;
    }
    None
}

/// The text of a link whose `[` is at `open`, and where it ends: `None` if it is no link.
fn link(chars: &[char], closing: &[Option<usize>], open: usize) -> Option<(String, usize)> {
    let close = closing.get(open).copied().flatten()?;
    let label: String = chars[open + 1..close].iter().collect();
    match chars.get(close + 1) {
        // `(url)`, `(url "title")`, with parentheses in the address (`Foo_(bar)`).
        Some('(') => {
            let mut depth = 0usize;
            for (j, c) in chars.iter().enumerate().skip(close + 1).take(MAX_REACH) {
                match c {
                    '(' => depth += 1,
                    ')' => {
                        depth -= 1;
                        if depth == 0 {
                            return Some((label, j + 1));
                        }
                    }
                    _ => {}
                }
            }
            None
        }
        // `[text][ref]`.
        Some('[') => {
            let end = chars[close + 2..]
                .iter()
                .take(MAX_REACH)
                .position(|c| matches!(c, ']' | '['))?;
            (chars[close + 2 + end] == ']').then_some((label, close + 2 + end + 1))
        }
        _ => None,
    }
}

/// `<https://…>` at `open`: the address, and where it ends.
fn autolink(chars: &[char], open: usize) -> Option<(String, usize)> {
    let rest = &chars[open + 1..];
    let starts = |prefix: &str| {
        rest.len() >= prefix.len() && rest.iter().zip(prefix.chars()).all(|(a, b)| *a == b)
    };
    if !starts("http://") && !starts("https://") {
        return None;
    }
    let close = rest
        .iter()
        .take(MAX_REACH)
        .position(|c| matches!(c, '>' | '<') || c.is_whitespace())?;
    (rest[close] == '>').then(|| (rest[..close].iter().collect(), open + 1 + close + 1))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn headings_lists_links_and_emphasis_become_text() {
        let notes = "## What's changed\r\n\
            \r\n\
            * **Test my laptop** for other models ([#12](https://github.com/x/y/pull/12))\r\n\
            - Fan speeds on __2023__ and *newer* models\r\n\
            \x20 - nested `item`\r\n\
            + ~~old~~ plus\r\n\
            1. First\r\n\
            - [x] done\r\n\
            \r\n\
            \r\n\
            \r\n\
            > A quote with a <https://example.org/a> link\r\n\
            ---\r\n\
            ### Install ###\r\n\
            ![screenshot](https://example.org/s.png) and [ref][1]\r\n\
            Keep snake_case and 3 * 4 \\* 5\r\n\
            <!-- hidden\r\nnote -->\r\n\
            **Full Changelog**: https://github.com/x/y/compare/a...b\r\n";
        assert_eq!(
            to_text(notes),
            "What's changed\n\
             \n\
             • Test my laptop for other models (#12)\n\
             • Fan speeds on 2023 and newer models\n\
             \x20 • nested item\n\
             • old plus\n\
             1. First\n\
             • done\n\
             \n\
             A quote with a https://example.org/a link\n\
             \n\
             Install\n\
             screenshot and ref\n\
             Keep snake_case and 3 * 4 * 5\n\
             \n\
             Full Changelog: https://github.com/x/y/compare/a...b"
        );
    }

    #[test]
    fn code_blocks_keep_their_lines() {
        let notes =
            "Update:\n\n```sh\nsudo apt update && sudo apt upgrade\n```\n\n~~~\n**as is**\n~~~";
        assert_eq!(
            to_text(notes),
            "Update:\n\nsudo apt update && sudo apt upgrade\n\n**as is**"
        );
    }

    #[test]
    fn what_is_no_markdown_stays() {
        assert_eq!(to_text(""), "");
        assert_eq!(to_text("\n\n  \n"), "");
        assert_eq!(
            to_text("#hashtag [not a link] <b>"),
            "#hashtag [not a link] <b>"
        );
        assert_eq!(to_text("[unclosed](x"), "[unclosed](x");
        assert_eq!(to_text("<!-- never closed"), "");
        assert_eq!(to_text("ünïcödé — “quotes”"), "ünïcödé — “quotes”");
    }

    /// Code is shown as it is, and a mark that pairs with no other stays: names of files, paths
    /// and commands copied from the notes are right.
    #[test]
    fn code_and_lone_marks_stay_as_they_are() {
        for (notes, text) in [
            (
                "Install `legion-control_0.2.0~beta3-1_amd64.deb` with apt",
                "Install legion-control_0.2.0~beta3-1_amd64.deb with apt",
            ),
            (
                "Settings live in ~/.config/legion-control/settings.json",
                "Settings live in ~/.config/legion-control/settings.json",
            ),
            (
                "Remove /var/lib/pacman/local/legion-control-*",
                "Remove /var/lib/pacman/local/legion-control-*",
            ),
            ("2*3 and 2 * 3", "2*3 and 2 * 3"),
            ("Use `my_var_` names", "Use my_var_ names"),
            ("Run ``a `b` c`` now", "Run a `b` c now"),
            ("`` ` ``", "`"),
            ("An `unclosed span", "An `unclosed span"),
            ("`**as is**` and **bold**", "**as is** and bold"),
            (
                "0.2.0~beta3 and ~one~ and ~~two~~",
                "0.2.0~beta3 and ~one~ and two",
            ),
            ("a ~~~not struck~~~", "a ~~~not struck~~~"),
            (
                "[Wiki](https://en.wikipedia.org/wiki/Foo_(bar)) here",
                "Wiki here",
            ),
            ("[a](b \"title\") c", "a c"),
            ("a_b_c and _x_ and __y__", "a_b_c and x and y"),
            ("***both*** and **a *b* c**", "both and a b c"),
            ("*open only and close* only*", "open only and close only*"),
            ("**Full Changelog**: v1...v2", "Full Changelog: v1...v2"),
            ("x <https://a.example/b c> y", "x <https://a.example/b c> y"),
            ("\\*not italic\\*", "*not italic*"),
        ] {
            assert_eq!(to_text(notes), text, "{notes}");
        }
    }

    /// Lines full of brackets, backticks and marks cost little.
    #[test]
    fn long_odd_lines_cost_little() {
        for c in ['[', '<', '`', '*', '_', '(', '~'] {
            let line: String = std::iter::repeat_n(c, 20_000).collect();
            let line = format!("x {line}");
            assert_eq!(to_text(&line), line, "{c}");
        }
        let links = "[a](x".repeat(5_000);
        assert_eq!(to_text(&links), links);
    }
}

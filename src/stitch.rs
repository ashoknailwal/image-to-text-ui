//! Text cleanup and page stitching.
//!
//! Consecutive pages often repeat a few lines where one screenshot or scan
//! overlaps the next. `similar` gives us a character-level diff so those
//! repeated lines can be matched even when OCR produced small differences
//! (whitespace, case, punctuation). The largest matching suffix/prefix wins
//! and is removed from the following page.

use chrono::{SecondsFormat, Utc};
use serde::Serialize;
use similar::{ChangeTag, TextDiff};

/// Never consider more than this many lines as overlap at one page boundary.
pub const MAX_OVERLAP_LINES: usize = 40;

const FUZZY_LINE_MIN_CHARS: usize = 10;
const FUZZY_LINE_MIN_RATIO: f32 = 0.93;
const OVERLAP_MIN_RATIO: f32 = 0.93;
/// A single repeated line is only trimmed when it is long enough to be
/// distinctive. This avoids eating headings such as "Introduction".
const SINGLE_LINE_MIN_CHARS: usize = 32;

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
pub struct ResultPage {
    /// 1-based position of the source image in the uploaded queue.
    pub index: usize,
    pub filename: String,
    /// Page text after removing any overlap with the previous page.
    pub text: String,
    pub overlap_lines_removed: usize,
    pub characters: usize,
}

#[derive(Clone, Debug, Serialize)]
pub struct JobResult {
    pub pages: Vec<ResultPage>,
    pub markdown: String,
    pub text: String,
    /// Total number of duplicate lines trimmed across all page joins.
    pub overlaps_removed: usize,
    /// Number of page boundaries where an overlap was trimmed.
    pub overlap_joins: usize,
    /// Characters in the stitched pages.
    pub characters: usize,
    pub generated_at: String,
    pub model: String,
}

#[derive(Clone, Debug)]
pub struct StitchAccumulator {
    model: String,
    pages: Vec<ResultPage>,
    overlaps_removed: usize,
    overlap_joins: usize,
    generated_at: String,
}

impl StitchAccumulator {
    pub fn new(model: impl Into<String>) -> Self {
        Self {
            model: model.into(),
            pages: Vec::new(),
            overlaps_removed: 0,
            overlap_joins: 0,
            generated_at: now_iso(),
        }
    }

    /// Append a page and return how many leading lines were trimmed as overlap.
    pub fn push(&mut self, index: usize, filename: impl Into<String>, raw_text: &str) -> usize {
        let filename = filename.into();
        let raw = raw_text.trim();
        let overlap = self
            .pages
            .iter()
            .rev()
            .find(|page| !page.text.trim().is_empty())
            .map(|previous| find_overlap(&previous.text, raw))
            .unwrap_or(0);
        let stitched = if overlap > 0 {
            drop_leading_lines(raw, overlap)
        } else {
            raw.to_string()
        };
        if overlap > 0 {
            self.overlaps_removed += overlap;
            self.overlap_joins += 1;
        }
        let characters = stitched.chars().count();
        self.pages.push(ResultPage {
            index,
            filename,
            text: stitched,
            overlap_lines_removed: overlap,
            characters,
        });
        overlap
    }

    pub fn last_page(&self) -> Option<&ResultPage> {
        self.pages.last()
    }

    pub fn to_result(&self) -> JobResult {
        let characters = self.pages.iter().map(|page| page.characters).sum();
        let document = self.render_document();
        JobResult {
            pages: self.pages.clone(),
            markdown: document.clone(),
            text: document,
            overlaps_removed: self.overlaps_removed,
            overlap_joins: self.overlap_joins,
            characters,
            generated_at: self.generated_at.clone(),
            model: self.model.clone(),
        }
    }

    /// Join the stitched page bodies into one continuous document. Page
    /// markers are intentionally omitted so downloads read as a single file.
    fn render_document(&self) -> String {
        let mut out = String::new();
        for page in &self.pages {
            let body = page.text.trim();
            if body.is_empty() {
                continue;
            }
            if !out.is_empty() {
                out.push_str("\n\n");
            }
            out.push_str(body);
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out
    }
}

/// Normalize raw LLM output: line endings, control characters, trailing spaces,
/// blank-line runs, and a response wrapped entirely in a code fence.
pub fn clean_model_output(raw: &str) -> String {
    let normalized = raw.replace("\r\n", "\n").replace('\r', "\n");
    let without_controls: String = normalized
        .chars()
        .filter(|ch| *ch == '\n' || *ch == '\t' || !ch.is_control())
        .collect();
    let mut lines: Vec<String> = without_controls
        .lines()
        .map(|line| line.trim_end().to_string())
        .collect();
    trim_blank_edges(&mut lines);

    let fence_count = lines
        .iter()
        .filter(|line| line.trim_start().starts_with("```"))
        .count();
    let starts_with_fence = lines
        .first()
        .is_some_and(|line| line.trim_start().starts_with("```"));
    let ends_with_fence = lines
        .last()
        .is_some_and(|line| line.trim() == "```");
    if fence_count == 2 && starts_with_fence && ends_with_fence {
        lines.remove(0);
        lines.pop();
        trim_blank_edges(&mut lines);
    }

    let mut out = String::new();
    let mut blank_run = 0usize;
    for line in lines {
        if line.trim().is_empty() {
            blank_run += 1;
            if blank_run > 1 {
                continue;
            }
            out.push('\n');
        } else {
            blank_run = 0;
            out.push_str(&line);
            out.push('\n');
        }
    }
    out.trim().to_string()
}

/// Find how many lines at the start of `next` repeat the end of `previous`.
pub fn find_overlap(previous: &str, next: &str) -> usize {
    let previous_lines: Vec<&str> = previous.lines().collect();
    let next_lines: Vec<&str> = next.lines().collect();
    let max_overlap = previous_lines
        .len()
        .min(next_lines.len())
        .min(MAX_OVERLAP_LINES);
    for overlap in (1..=max_overlap).rev() {
        let tail = &previous_lines[previous_lines.len() - overlap..];
        let head = &next_lines[..overlap];
        if overlap_matches(tail, head) {
            return overlap;
        }
    }
    0
}

fn overlap_matches(tail: &[&str], head: &[&str]) -> bool {
    let mut non_empty = 0usize;
    let mut weighted_similarity = 0.0f32;
    let mut total_weight = 0.0f32;

    for (left, right) in tail.iter().zip(head.iter()) {
        let left = normalize_line(left);
        let right = normalize_line(right);
        if left.is_empty() || right.is_empty() {
            if left.is_empty() && right.is_empty() {
                continue;
            }
            return false;
        }
        non_empty += 1;
        let left_len = left.chars().count();
        let right_len = right.chars().count();
        let weight = left_len.max(right_len) as f32;

        let ratio = if left == right {
            1.0
        } else {
            if left_len.min(right_len) < FUZZY_LINE_MIN_CHARS {
                return false;
            }
            let (short, long) = if left_len <= right_len {
                (left_len, right_len)
            } else {
                (right_len, left_len)
            };
            if (long - short) as f32 / long as f32 > 0.20 {
                return false;
            }
            // "Chapter 1" vs "Chapter 2" is a changed heading, not an OCR
            // variation of the same repeated line.
            if digit_pattern(&left) == digit_pattern(&right) {
                return false;
            }
            let ratio = char_similarity(&left, &right);
            if ratio < FUZZY_LINE_MIN_RATIO {
                return false;
            }
            ratio
        };

        weighted_similarity += ratio * weight;
        total_weight += weight;
    }

    if non_empty == 0 || total_weight == 0.0 {
        return false;
    }
    if weighted_similarity / total_weight < OVERLAP_MIN_RATIO {
        return false;
    }
    if non_empty == 1 {
        let distinctive_chars = tail
            .iter()
            .map(|line| normalize_line(line))
            .find(|line| !line.is_empty())
            .map(|line| line.chars().count())
            .unwrap_or(0);
        if distinctive_chars < SINGLE_LINE_MIN_CHARS {
            return false;
        }
    }
    true
}

fn normalize_line(line: &str) -> String {
    line.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn digit_pattern(line: &str) -> String {
    line.chars()
        .map(|ch| if ch.is_ascii_digit() { '#' } else { ch })
        .collect()
}

/// Character-level similarity in 0.0..=1.0 powered by `similar`.
fn char_similarity(left: &str, right: &str) -> f32 {
    let diff = TextDiff::from_chars(left, right);
    let mut equal = 0usize;
    let mut total = 0usize;
    for change in diff.iter_all_changes() {
        total += 1;
        if change.tag() == ChangeTag::Equal {
            equal += 1;
        }
    }
    if total == 0 {
        1.0
    } else {
        equal as f32 / total as f32
    }
}

fn drop_leading_lines(text: &str, count: usize) -> String {
    let lines: Vec<&str> = text.lines().collect();
    if count >= lines.len() {
        String::new()
    } else {
        lines[count..].join("\n").trim().to_string()
    }
}

fn trim_blank_edges(lines: &mut Vec<String>) {
    while lines.first().is_some_and(|line| line.trim().is_empty()) {
        lines.remove(0);
    }
    while lines.last().is_some_and(|line| line.trim().is_empty()) {
        lines.pop();
    }
}

fn now_iso() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Secs, true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleans_code_fences_and_blank_runs() {
        let raw = "```markdown\r\n\r\n\r\nHello   \r\nworld\r\n\r\n\r\n\r\nBye\r\n```\r\n";
        assert_eq!(clean_model_output(raw), "Hello\nworld\n\nBye");
    }

    #[test]
    fn keeps_nested_fences_intact() {
        let raw = "```rust\nfn main() {}\n```\n\nAfter";
        assert_eq!(clean_model_output(raw), "```rust\nfn main() {}\n```\n\nAfter");
    }

    #[test]
    fn trims_empty_response() {
        assert_eq!(clean_model_output("  \n\n \t"), "");
    }

    #[test]
    fn finds_exact_multiline_overlap() {
        let previous = "Alpha line\nBeta line\nGamma line\nDelta line";
        let next = "Gamma line\nDelta line\nEpsilon line";
        assert_eq!(find_overlap(previous, next), 2);
        assert_eq!(drop_leading_lines(next, 2), "Epsilon line");
    }

    #[test]
    fn finds_fuzzy_overlap_across_punctuation_and_spacing() {
        let previous = "The quick brown fox jumps over the lazy dog.\nSecond line of the page.";
        let next =
            "The  quick brown fox jumps over the lazy dog,\nSecond line of the page.\nNew content here.";
        assert_eq!(find_overlap(previous, next), 2);
        assert_eq!(drop_leading_lines(next, 2), "New content here.");
    }

    #[test]
    fn does_not_stitch_changed_page_numbers() {
        let previous = "Chapter 1: Introduction to Rust\nSome body text here.";
        let next = "Chapter 2: Introduction to Rust\nSome body text here.";
        assert_eq!(find_overlap(previous, next), 0);
    }

    #[test]
    fn does_not_trim_short_single_lines() {
        let previous = "Introduction";
        let next = "Introduction\nBody text follows.";
        assert_eq!(find_overlap(previous, next), 0);
    }

    #[test]
    fn trims_long_single_line_overlap() {
        let line = "This single repeated sentence is long enough to be distinctive.";
        let previous = format!("Earlier paragraph.\n{line}");
        let next = format!("{line}\nNext paragraph.");
        assert_eq!(find_overlap(&previous, &next), 1);
    }

    #[test]
    fn accumulator_stitches_pages_and_builds_documents() {
        let mut stitcher = StitchAccumulator::new("test-model");
        assert_eq!(
            stitcher.push(
                1,
                "page-1.png",
                "First paragraph of the report.\nThis line is repeated at the top of the next page."
            ),
            0
        );
        assert_eq!(
            stitcher.push(
                2,
                "page-2.png",
                "This line is repeated at the top of the next page.\nSecond paragraph of the report."
            ),
            1
        );
        assert_eq!(stitcher.push(3, "page-3.png", ""), 0);

        let result = stitcher.to_result();
        assert_eq!(result.pages.len(), 3);
        assert_eq!(result.overlaps_removed, 1);
        assert_eq!(result.overlap_joins, 1);
        assert_eq!(
            result.pages[1].text,
            "Second paragraph of the report."
        );
        let expected = "First paragraph of the report.\n\
This line is repeated at the top of the next page.\n\n\
Second paragraph of the report.\n";
        assert_eq!(result.text, expected);
        assert_eq!(result.markdown, expected);
        assert!(!result.text.contains("Page 1"));
        assert!(!result.text.contains("Page 2"));
        assert!(!result.text.contains("====="));
        assert!(!result.markdown.contains("## Page"));
        assert!(!result.markdown.contains("Extracted Text"));
    }
}

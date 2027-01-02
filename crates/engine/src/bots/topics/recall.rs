//! Turn 1 high-threshold local relevance recall for fresh workspace topics.
//!
//! Purely local (zero external LLM calls), never mutates the frozen system
//! prompt (100% prompt-cache preserving), and strictly high-precision so
//! unrelated prompts or short greetings produce zero injection.
//!
//! Dual retrieval sources:
//! 1. Recent workspace-visible conversations (open sibling topics, recently
//!    closed topics, and visible project sessions) via the existing SQLite
//!    FTS5 `trigram` index (`self.inner.index`) with a bounded local scan
//!    fallback for brand-new unindexed transcripts.
//! 2. Visible Memory subfiles (non-`MEMORY.md`, since `MEMORY.md` is already
//!    injected into `<memory>`).

use std::collections::{HashMap, HashSet};

use cypher_proto::{self as p, Bot, BotOrigin, BotSegment, BotThread, Chat, SegmentState, Space};

use super::{day, quoted_title, segments};
use crate::bots::Bots;
use crate::bots::prompt::space_name;
use crate::bots::tools::entry_text;
use crate::memory::MemorySubfile;

/// First line of the Turn 1 local relevance recall block.
pub(crate) const RECALL_HEAD: &str = "[Relevant recent context for this message]";

/// Hard character budget for the entire Turn 1 recall block.
pub(crate) const RECALL_MAX_CHARS: usize = 1_500;
const RECALL_MAX_ITEMS: usize = 4;
const RECALL_MAX_CHAT_ITEMS: usize = 3;
const RECALL_MAX_MEMORY_ITEMS: usize = 2;
const RECALL_EXCERPT_CHARS: usize = 200;
const RECALL_CANDIDATE_CHATS: usize = 60;
const RECALL_INDEX_LIMIT: usize = 240;
const RECALL_UNINDEXED_SCAN_MAX: usize = 20;
const RECALL_UNINDEXED_ENTRIES_MAX: usize = 200;
const HOUR_MS: i64 = 3_600_000;

/// English conversational stopwords dropped before retrieval.
const EN_STOPWORDS: &[&str] = &[
    "a",
    "about",
    "after",
    "again",
    "all",
    "also",
    "am",
    "an",
    "and",
    "any",
    "anything",
    "are",
    "as",
    "at",
    "be",
    "because",
    "been",
    "before",
    "being",
    "between",
    "both",
    "but",
    "by",
    "can",
    "continue",
    "could",
    "did",
    "do",
    "does",
    "doing",
    "done",
    "down",
    "during",
    "each",
    "few",
    "for",
    "from",
    "further",
    "get",
    "go",
    "going",
    "good",
    "got",
    "great",
    "had",
    "has",
    "have",
    "having",
    "he",
    "hello",
    "help",
    "her",
    "here",
    "hers",
    "hey",
    "hi",
    "him",
    "his",
    "how",
    "i",
    "if",
    "in",
    "into",
    "is",
    "it",
    "its",
    "just",
    "know",
    "let",
    "lets",
    "like",
    "look",
    "make",
    "may",
    "me",
    "might",
    "more",
    "most",
    "much",
    "must",
    "my",
    "need",
    "new",
    "next",
    "nice",
    "no",
    "not",
    "now",
    "of",
    "off",
    "ok",
    "okay",
    "on",
    "once",
    "one",
    "only",
    "or",
    "other",
    "our",
    "out",
    "over",
    "own",
    "please",
    "pls",
    "quick",
    "really",
    "right",
    "same",
    "say",
    "see",
    "she",
    "should",
    "so",
    "some",
    "something",
    "start",
    "still",
    "such",
    "sure",
    "take",
    "tell",
    "than",
    "thank",
    "thanks",
    "that",
    "the",
    "their",
    "them",
    "then",
    "there",
    "these",
    "they",
    "thing",
    "things",
    "think",
    "this",
    "those",
    "through",
    "to",
    "today",
    "too",
    "try",
    "under",
    "up",
    "us",
    "use",
    "very",
    "want",
    "was",
    "we",
    "well",
    "were",
    "what",
    "when",
    "where",
    "which",
    "while",
    "who",
    "why",
    "will",
    "with",
    "would",
    "yes",
    "yet",
    "you",
    "your",
];

/// Generic development words kept at reduced weight so they assist ranking
/// alongside real domain terms without triggering false positives alone.
const EN_GENERIC: &[&str] = &[
    "add", "app", "bug", "build", "change", "changes", "check", "clean", "code", "config", "data",
    "debug", "dev", "edit", "error", "feature", "file", "files", "fix", "function", "issue",
    "issues", "list", "log", "logs", "message", "mode", "page", "plan", "problem", "project",
    "read", "refactor", "remove", "run", "script", "search", "session", "set", "show", "state",
    "status", "step", "task", "test", "tests", "time", "tool", "topic", "type", "update", "view",
    "work", "write",
];

/// Multi-character Chinese conversational fillers stripped before CJK chunking.
/// Ordered longest-first.
const ZH_FILLERS: &[&str] = &[
    "能不能",
    "为什么",
    "有没有",
    "是不是",
    "看一下",
    "查一下",
    "说一下",
    "问一下",
    "帮我看",
    "帮我",
    "请问",
    "一下",
    "一个",
    "这个",
    "那个",
    "这些",
    "那些",
    "怎么",
    "什么",
    "可以",
    "能否",
    "需要",
    "想要",
    "觉得",
    "感觉",
    "刚才",
    "上次",
    "之前",
    "现在",
    "目前",
    "今天",
    "昨天",
    "最近",
    "看看",
    "处理",
    "东西",
    "事情",
    "你好",
    "谢谢",
    "感谢",
    "好的",
    "可以",
    "继续",
    "开始",
    "哪里",
    "如何",
    "是否",
    "已经",
    "或者",
    "因为",
    "所以",
    "但是",
    "如果",
    "然后",
    "以及",
    "关于",
    "这里",
    "那里",
    "我们",
    "你们",
    "他们",
    "自己",
    "应该",
    "可能",
    "直接",
    "一起",
];

/// Single-character Chinese grammatical particles and filler characters used
/// as chunk boundaries.
const ZH_SPLIT_CHARS: &[char] = &[
    '的', '了', '着', '过', '吗', '呢', '吧', '啊', '呀', '哦', '嗯', '哈', '和', '与', '或', '及',
    '在', '把', '被', '给', '让', '向', '往', '从', '对', '就', '也', '都', '还', '又', '再', '很',
    '太', '更', '最', '不', '没', '有', '是', '这', '那', '我', '你', '他', '她', '它', '们', '里',
    '中', '上', '下', '去', '来', '到', '会', '要', '能', '想', '说', '做', '用', '看', '写', '改',
    '弄', '搞', '按', '照', '为', '之', '其', '所', '以', '而', '并', '且', '但', '却', '只', '才',
    '刚', '先', '后', '再', '很', '挺', '真', '太',
];

/// Generic 2-char Chinese words kept at reduced weight so they never trigger
/// recall on their own.
const ZH_GENERIC: &[&str] = &[
    "问题", "文件", "代码", "测试", "配置", "修复", "修改", "功能", "脚本", "项目", "方案", "设计",
    "逻辑", "接口", "数据", "状态", "页面", "工具", "内容", "信息", "方式", "地方", "原因", "结果",
    "部分", "情况", "记录", "文档", "系统", "服务", "模块", "步骤", "任务",
];

#[derive(Debug, Clone)]
enum ConceptKind {
    Latin {
        token: String,
        require_boundary: bool,
        high_specificity: bool,
    },
    Cjk {
        chunk: String,
        chars: Vec<char>,
        high_specificity: bool,
    },
}

#[derive(Debug, Clone)]
struct Concept {
    kind: ConceptKind,
    weight: f64,
    is_strong: bool,
}

#[derive(Debug, Clone)]
pub(super) struct QueryPlan {
    concepts: Vec<Concept>,
    /// Terms fed to SQLite `search_any` (and fallback scan).
    search_terms: Vec<String>,
    /// Highlight / excerpt anchor needles.
    needles: Vec<String>,
    total_weight: f64,
}

#[derive(Debug, Default)]
struct MatchEval {
    matched_weight: f64,
    strong_hits: usize,
    high_specificity_single: bool,
    matched_needles: Vec<String>,
}

enum RecallKind {
    Topic {
        seq: u32,
        title: String,
        meta: String,
        session_id: String,
    },
    Session {
        title: String,
        meta: String,
        session_id: String,
    },
    Memory {
        path: String,
    },
}

struct RecallCandidate {
    kind: RecallKind,
    excerpt: String,
    score: f64,
    is_memory: bool,
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF | 0x20000..=0x2A6DF
    )
}

fn is_latin_ident(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

/// Extract structured high-signal query concepts from a raw user prompt.
/// Returns `None` for slash commands, short messages (< 4 meaningful chars),
/// greetings, or prompts with no high-signal terms.
pub(super) fn extract_query(prompt: &str) -> Option<QueryPlan> {
    let trimmed = prompt.trim();
    if trimmed.is_empty() || trimmed.starts_with('/') {
        return None;
    }
    let meaningful_chars = trimmed
        .chars()
        .filter(|c| c.is_alphanumeric() || is_cjk(*c))
        .count();
    if meaningful_chars < 4 {
        return None;
    }

    let mut concepts: Vec<Concept> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    let mut search_terms: Vec<String> = Vec::new();
    let mut seen_terms: HashSet<String> = HashSet::new();
    let mut needles: Vec<String> = Vec::new();

    let mut push_term = |term: String| {
        if term.chars().count() >= 2 && seen_terms.insert(term.clone()) {
            search_terms.push(term);
        }
    };

    // Pass 1: split into Latin identifier runs and CJK runs.
    let chars: Vec<char> = trimmed.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if is_latin_ident(c) {
            let start = i;
            while i < chars.len() && is_latin_ident(chars[i]) {
                i += 1;
            }
            let raw: String = chars[start..i].iter().collect();
            let lower = raw.to_lowercase();
            let len = lower.len();
            if len < 2 || EN_STOPWORDS.contains(&lower.as_str()) {
                continue;
            }
            // Pure numbers under 4 digits (e.g. "1", "42") are noisy.
            if lower.chars().all(|ch| ch.is_ascii_digit()) && len < 4 {
                continue;
            }
            let generic = EN_GENERIC.contains(&lower.as_str());
            // Keep 2-char Latin tokens only if uppercase/acronym or digit-bearing (e.g. UI, PR, CI, DO, V2).
            if len == 2
                && (generic
                    || !raw
                        .chars()
                        .any(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit()))
                && !matches!(
                    lower.as_str(),
                    "ui" | "pr" | "ci" | "db" | "kv" | "do" | "os" | "ai" | "io" | "ip" | "qa"
                )
            {
                continue;
            }
            if !seen.insert(lower.clone()) {
                continue;
            }
            let is_camel_case = raw.chars().any(|ch| ch.is_ascii_lowercase())
                && raw.chars().skip(1).any(|ch| ch.is_ascii_uppercase());
            let has_sep_or_digit = raw.contains('_') || raw.chars().any(|ch| ch.is_ascii_digit());
            let high_specificity =
                !generic && (is_camel_case || (has_sep_or_digit && len >= 4) || len >= 12);
            let weight = if generic {
                0.45
            } else if high_specificity {
                1.3
            } else if len >= 5 {
                1.1
            } else {
                1.0
            };
            let is_strong = !generic;
            push_term(lower.clone());
            // For snake_case identifiers like `bot_schedule`, also search informative parts if needed.
            if lower.contains('_') {
                for part in lower.split('_') {
                    if part.len() >= 3
                        && !EN_STOPWORDS.contains(&part)
                        && !EN_GENERIC.contains(&part)
                    {
                        push_term(part.to_string());
                    }
                }
            }
            needles.push(lower.clone());
            concepts.push(Concept {
                kind: ConceptKind::Latin {
                    token: lower,
                    require_boundary: !raw.contains('_'),
                    high_specificity,
                },
                weight,
                is_strong,
            });
        } else if is_cjk(c) {
            let start = i;
            while i < chars.len() && is_cjk(chars[i]) {
                i += 1;
            }
            let run: String = chars[start..i].iter().collect();
            for chunk in segment_cjk_run(&run) {
                let chunk_chars: Vec<char> = chunk.chars().collect();
                let clen = chunk_chars.len();
                if clen < 2 || !seen.insert(chunk.clone()) {
                    continue;
                }
                let generic = clen == 2 && ZH_GENERIC.contains(&chunk.as_str());
                let high_specificity = !generic && clen >= 3;
                let weight = if generic {
                    0.45
                } else if clen >= 4 {
                    (0.32 * clen as f64).min(2.0)
                } else if clen == 3 {
                    1.2
                } else {
                    1.0
                };
                if clen <= 3 {
                    push_term(chunk.clone());
                    needles.push(chunk.clone());
                } else {
                    // Add sliding 3-grams (for FTS5 trigram) and non-overlapping/sliding 2-grams.
                    for win in chunk_chars.windows(3).take(6) {
                        let s: String = win.iter().collect();
                        push_term(s);
                    }
                    for win in chunk_chars.windows(2).take(8) {
                        let s: String = win.iter().collect();
                        if !ZH_GENERIC.contains(&s.as_str()) {
                            push_term(s.clone());
                            needles.push(s);
                        }
                    }
                    needles.push(chunk.clone());
                }
                concepts.push(Concept {
                    kind: ConceptKind::Cjk {
                        chunk,
                        chars: chunk_chars,
                        high_specificity,
                    },
                    weight,
                    is_strong: !generic,
                });
            }
        } else {
            i += 1;
        }
    }

    let strong_count = concepts.iter().filter(|c| c.is_strong).count();
    if strong_count == 0 || search_terms.is_empty() {
        return None;
    }
    let total_weight: f64 = concepts.iter().map(|c| c.weight).sum();
    if total_weight <= 0.0 {
        return None;
    }

    Some(QueryPlan {
        concepts,
        search_terms,
        needles,
        total_weight,
    })
}

/// Split a contiguous CJK string into content chunks by removing multi-char
/// conversational fillers and splitting on single-char grammatical particles.
fn segment_cjk_run(run: &str) -> Vec<String> {
    // Replace multi-char fillers with spaces so chunks break cleanly around them.
    let mut masked = run.to_string();
    for filler in ZH_FILLERS {
        if masked.contains(filler) {
            masked = masked.replace(filler, " ");
        }
    }
    let mut out = Vec::new();
    for part in masked.split_whitespace() {
        let mut cur = String::new();
        for ch in part.chars() {
            if ZH_SPLIT_CHARS.contains(&ch) {
                if cur.chars().count() >= 2 {
                    out.push(std::mem::take(&mut cur));
                } else {
                    cur.clear();
                }
            } else {
                cur.push(ch);
            }
        }
        if cur.chars().count() >= 2 {
            out.push(cur);
        }
    }
    out
}

/// Case-insensitive word/camelCase-boundary match for short Latin tokens
/// (length <= 4) so `"org"` matches `"Org"`, `"org_id"`, `"multiOrg"`,
/// `"orgId"` and `"热切 Org 的"`, while rejecting `"forgot"` or `"reorganize"`.
fn contains_latin_boundary(original: &str, lower: &str, needle: &str) -> bool {
    if needle.is_empty() || lower.len() < needle.len() {
        return false;
    }
    let orig_bytes = original.as_bytes();
    let lower_bytes = lower.as_bytes();
    let nlen = needle.len();
    let mut pos = 0;
    while let Some(rel) = lower[pos..].find(needle) {
        let start = pos + rel;
        let end = start + nlen;
        let left_ok = start == 0 || {
            let prev = lower_bytes[start - 1];
            (!prev.is_ascii_alphanumeric() && prev != b'_')
                || (orig_bytes.len() == lower_bytes.len()
                    && orig_bytes[start - 1].is_ascii_lowercase()
                    && orig_bytes[start].is_ascii_uppercase())
        };
        let right_ok = end == lower_bytes.len() || {
            let next = lower_bytes[end];
            (!next.is_ascii_alphanumeric() && next != b'_')
                || (orig_bytes.len() == lower_bytes.len()
                    && orig_bytes[end - 1].is_ascii_lowercase()
                    && orig_bytes[end].is_ascii_uppercase())
        };
        if left_ok && right_ok {
            return true;
        }
        pos = start + 1;
    }
    false
}

/// Fraction of characters in a >= 4-char CJK chunk covered by 2+ char
/// contiguous substrings present in `haystack`, plus distinct non-generic
/// 2-char matches.
fn cjk_span_coverage(chunk_chars: &[char], haystack: &str) -> (f64, usize, Vec<String>) {
    let n = chunk_chars.len();
    let mut covered = vec![false; n];
    let mut matched = Vec::new();
    // Check 3-grams then 2-grams.
    for w in [3usize, 2usize] {
        if n < w {
            continue;
        }
        for start in 0..=n - w {
            let sub: String = chunk_chars[start..start + w].iter().collect();
            if haystack.contains(&sub) {
                for slot in &mut covered[start..start + w] {
                    *slot = true;
                }
                if !ZH_GENERIC.contains(&sub.as_str()) && !matched.contains(&sub) {
                    matched.push(sub);
                }
            }
        }
    }
    let cov_count = covered.iter().filter(|&&b| b).count();
    let frac = cov_count as f64 / n as f64;
    let strong_units = if cov_count >= 4 {
        2
    } else if cov_count >= 2 && !matched.is_empty() {
        1
    } else {
        0
    };
    (frac, strong_units, matched)
}

/// Evaluate how well `(title_orig, body_orig)` matches `plan`.
fn evaluate_match(plan: &QueryPlan, title_orig: &str, body_orig: &str) -> MatchEval {
    let title_lower = title_orig.to_lowercase();
    let body_lower = body_orig.to_lowercase();
    let mut eval = MatchEval::default();

    for concept in &plan.concepts {
        match &concept.kind {
            ConceptKind::Latin {
                token,
                require_boundary,
                high_specificity,
            } => {
                let in_title = if *require_boundary {
                    contains_latin_boundary(title_orig, &title_lower, token)
                } else {
                    title_lower.contains(token)
                };
                let in_body = if *require_boundary {
                    contains_latin_boundary(body_orig, &body_lower, token)
                } else {
                    body_lower.contains(token)
                };
                if in_title || in_body {
                    let mult = if in_title { 1.25 } else { 1.0 };
                    eval.matched_weight += concept.weight * mult;
                    if concept.is_strong {
                        eval.strong_hits += 1;
                        if *high_specificity {
                            eval.high_specificity_single = true;
                        }
                    }
                    eval.matched_needles.push(token.clone());
                }
            }
            ConceptKind::Cjk {
                chunk,
                chars,
                high_specificity,
            } => {
                if chars.len() <= 3 {
                    let in_title = title_orig.contains(chunk);
                    let in_body = body_orig.contains(chunk);
                    if in_title || in_body {
                        let mult = if in_title { 1.25 } else { 1.0 };
                        eval.matched_weight += concept.weight * mult;
                        if concept.is_strong {
                            eval.strong_hits += 1;
                            if *high_specificity
                                && (in_title || body_orig.matches(chunk).count() >= 2)
                            {
                                eval.high_specificity_single = true;
                            }
                        }
                        eval.matched_needles.push(chunk.clone());
                    }
                } else {
                    let (t_frac, t_units, t_needles) = cjk_span_coverage(chars, title_orig);
                    let (b_frac, b_units, b_needles) = cjk_span_coverage(chars, body_orig);
                    let best_frac = t_frac.max(b_frac);
                    let best_units = t_units.max(b_units);
                    if best_units > 0 {
                        let mult = if t_frac >= b_frac && t_frac > 0.0 {
                            1.25
                        } else {
                            1.0
                        };
                        eval.matched_weight += concept.weight * best_frac * mult;
                        eval.strong_hits += best_units;
                        if best_frac >= 0.75 || t_frac >= 0.5 {
                            eval.high_specificity_single = true;
                        }
                        for n in t_needles.into_iter().chain(b_needles) {
                            if !eval.matched_needles.contains(&n) {
                                eval.matched_needles.push(n);
                            }
                        }
                    }
                }
            }
        }
    }
    eval
}

/// High-threshold precision gate: zero-noise priority. Unrelated conversations
/// or weak single-word coincidences must fail here.
fn passes_precision_gate(plan: &QueryPlan, eval: &MatchEval) -> bool {
    if eval.strong_hits == 0 {
        return false;
    }
    let coverage = (eval.matched_weight / plan.total_weight).min(1.0);
    if eval.strong_hits >= 2 {
        eval.matched_weight >= 1.6 && (coverage >= 0.30 || eval.matched_weight >= 2.2)
    } else {
        // Single strong concept: only accept if it's genuinely high-specificity
        // and covers a substantial fraction of a short focused prompt.
        eval.high_specificity_single && eval.matched_weight >= 1.2 && coverage >= 0.45
    }
}

fn recency_factor(age_ms: i64, is_open_sibling: bool) -> f64 {
    if is_open_sibling || age_ms <= 24 * HOUR_MS {
        1.35
    } else if age_ms <= 72 * HOUR_MS {
        1.20
    } else if age_ms <= 7 * 24 * HOUR_MS {
        1.05
    } else if age_ms <= 30 * 24 * HOUR_MS {
        0.90
    } else {
        0.75
    }
}

fn short_excerpt(text: &str, needles: &[String], max_chars: usize) -> String {
    let flat: String = text.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = flat.chars().collect();
    if chars.len() <= max_chars {
        return flat;
    }
    let lower: Vec<char> = chars
        .iter()
        .map(|c| c.to_lowercase().next().unwrap_or(*c))
        .collect();
    let first = needles
        .iter()
        .filter_map(|needle| {
            let n: Vec<char> = needle.to_lowercase().chars().collect();
            if n.is_empty() || n.len() > lower.len() {
                return None;
            }
            (0..=lower.len() - n.len()).find(|&idx| lower[idx..idx + n.len()] == n)
        })
        .min()
        .unwrap_or(0);
    let start = first.saturating_sub(45);
    let end = (start + max_chars).min(chars.len());
    let start = end.saturating_sub(max_chars).min(start);
    let mut snippet: String = chars[start..end].iter().collect();
    if start > 0 {
        snippet = format!("…{}", snippet.trim_start());
    }
    if end < chars.len() {
        snippet = format!("{}…", snippet.trim_end());
    }
    p::clip(&snippet, max_chars)
}

/// Format ranked candidates into the Turn 1 recall block within `RECALL_MAX_CHARS`.
fn format_recall(candidates: &[RecallCandidate]) -> Option<String> {
    if candidates.is_empty() {
        return None;
    }
    let footer = "(Local recall by Cypher — read_history / memory view for full details; ignore if unrelated.)";
    let mut lines = vec![RECALL_HEAD.to_string()];
    let mut chat_count = 0usize;
    let mut mem_count = 0usize;
    for item in candidates {
        if chat_count + mem_count >= RECALL_MAX_ITEMS {
            break;
        }
        if item.is_memory {
            if mem_count >= RECALL_MAX_MEMORY_ITEMS {
                continue;
            }
        } else if chat_count >= RECALL_MAX_CHAT_ITEMS {
            continue;
        }
        let line = match &item.kind {
            RecallKind::Topic {
                seq,
                title,
                meta,
                session_id,
            } => format!(
                "- Topic {seq}{title} ({meta}, session_id {session_id}): {}",
                item.excerpt
            ),
            RecallKind::Session {
                title,
                meta,
                session_id,
            } => format!(
                "- Session \"{title}\" ({meta}, session_id {session_id}): {}",
                item.excerpt
            ),
            RecallKind::Memory { path } => format!("- Memory {path}: {}", item.excerpt),
        };
        // Check budget with footer included before committing this line.
        let candidate_len = lines.iter().map(|l| l.chars().count() + 1).sum::<usize>()
            + line.chars().count()
            + 1
            + footer.chars().count();
        if candidate_len > RECALL_MAX_CHARS {
            // If we haven't added any item yet, clip the first item to fit.
            if chat_count + mem_count == 0 {
                let avail = RECALL_MAX_CHARS
                    .saturating_sub(RECALL_HEAD.chars().count() + footer.chars().count() + 4);
                if avail > 20 {
                    lines.push(p::clip(&line, avail));
                    if item.is_memory {
                        mem_count += 1;
                    } else {
                        chat_count += 1;
                    }
                }
            }
            break;
        }
        lines.push(line);
        if item.is_memory {
            mem_count += 1;
        } else {
            chat_count += 1;
        }
    }
    if chat_count + mem_count == 0 {
        return None;
    }
    lines.push(footer.to_string());
    let text = lines.join("\n");
    Some(p::clip(&text, RECALL_MAX_CHARS))
}

impl Bots {
    /// Run Turn 1 local relevance recall for a fresh workspace topic.
    /// Searches (1) recent workspace-visible topics/sessions via the SQLite
    /// FTS5 index (+ bounded unindexed fallback) and (2) visible Memory
    /// subfiles (excluding `MEMORY.md`). Returns `None` when nothing passes
    /// the high-precision threshold.
    pub(super) fn turn1_recall(
        &self,
        bot: &Bot,
        current_chat_id: &str,
        user_prompt: &str,
        now: i64,
    ) -> Option<String> {
        let plan = extract_query(user_prompt)?;
        let ws = &self.inner.workspace;
        let rows = segments(ws, &bot.id);
        let spaces = ws.read_spaces().unwrap_or_default();

        let mut candidates: Vec<RecallCandidate> = Vec::new();
        self.recall_recent_chats(
            bot,
            current_chat_id,
            &rows,
            &spaces,
            &plan,
            now,
            &mut candidates,
        );
        if let Some(memory) = self.memory() {
            let subfiles = memory.workspace_subfiles(bot);
            recall_memory_subfiles(&subfiles, &plan, now, &mut candidates);
        }

        candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
        format_recall(&candidates)
    }

    #[allow(clippy::too_many_arguments)]
    fn recall_recent_chats(
        &self,
        bot: &Bot,
        current_chat_id: &str,
        rows: &[BotSegment],
        spaces: &[Space],
        plan: &QueryPlan,
        now: i64,
        out: &mut Vec<RecallCandidate>,
    ) {
        let ws = &self.inner.workspace;
        let all_chats = ws.read_chats().unwrap_or_default();
        let mut visible: Vec<Chat> = all_chats
            .iter()
            .filter(|c| c.id != current_chat_id && c.memory.is_none())
            .filter(|c| {
                c.bot.as_ref().is_some_and(|m| {
                    m.bot_id == bot.id
                        && m.origin != BotOrigin::Peer
                        && matches!(m.thread, BotThread::Main | BotThread::Segment)
                })
            })
            .cloned()
            .collect();
        if bot.scope.transcripts {
            visible.extend(
                bot.scope
                    .visible_chats(&all_chats)
                    .into_iter()
                    .filter(|c| c.id != current_chat_id && c.memory.is_none())
                    .cloned(),
            );
        }
        let activity = |c: &Chat| c.last_message_at.unwrap_or(c.created_at).timestamp_millis();
        visible.sort_by(|a, b| activity(b).cmp(&activity(a)).then(a.id.cmp(&b.id)));
        visible.dedup_by(|a, b| a.id == b.id);
        visible.truncate(RECALL_CANDIDATE_CHATS);
        if visible.is_empty() {
            return;
        }

        let ids: Vec<String> = visible.iter().map(|c| c.id.clone()).collect();
        let lookup = self
            .inner
            .index
            .search_any(&plan.search_terms, &ids, RECALL_INDEX_LIMIT)
            .unwrap_or_default();

        // Group indexed hits by chat_id: (best_bm25, list of hit texts).
        let mut by_chat: HashMap<String, (f64, Vec<String>)> = HashMap::new();
        for hit in lookup.hits {
            let entry = by_chat.entry(hit.chat_id).or_insert((0.0, Vec::new()));
            if hit.score < entry.0 {
                entry.0 = hit.score;
            }
            if entry.1.len() < 8 {
                entry.1.push(hit.text);
            }
        }

        // Bounded fallback for very recent chats not yet in the SQLite index
        // (e.g. brand-new sibling topic before the 1.5s debounce completes).
        let mut scanned = 0usize;
        for chat in &visible {
            if lookup.indexed.contains_key(&chat.id) {
                continue;
            }
            if scanned >= RECALL_UNINDEXED_SCAN_MAX {
                break;
            }
            scanned += 1;
            if let Ok(Some(entries)) = self.inner.doc_host.read_transcript(&chat.id) {
                let mut texts = Vec::new();
                for entry in entries.iter().rev().take(RECALL_UNINDEXED_ENTRIES_MAX) {
                    let text = entry_text(entry);
                    if !text.trim().is_empty() {
                        texts.push(text);
                    }
                }
                if !texts.is_empty() {
                    by_chat.insert(chat.id.clone(), (0.0, texts));
                }
            }
        }

        let row_by_chat: HashMap<&str, &BotSegment> = rows
            .iter()
            .filter(|r| r.range.is_none())
            .map(|r| (r.chat_id.as_str(), r))
            .collect();

        for chat in &visible {
            let seg = row_by_chat.get(chat.id.as_str()).copied();
            let title_str = seg
                .and_then(|s| s.title.as_deref())
                .or(chat.title.as_deref())
                .unwrap_or("")
                .trim();
            let seg_summary = seg.and_then(|s| s.summary.as_deref()).unwrap_or("").trim();
            let (best_bm25, texts) = match by_chat.get(&chat.id) {
                Some((bm25, texts)) => (*bm25, texts.as_slice()),
                None if !title_str.is_empty() || !seg_summary.is_empty() => (0.0, &[][..]),
                None => continue,
            };

            // Combine summary + matched message texts for overall concept coverage.
            let mut combined = String::new();
            if !seg_summary.is_empty() {
                combined.push_str(seg_summary);
                combined.push('\n');
            }
            for t in texts {
                combined.push_str(t);
                combined.push('\n');
            }

            let eval = evaluate_match(plan, title_str, &combined);
            if !passes_precision_gate(plan, &eval) {
                continue;
            }

            // Pick the single best message (or summary) for the short excerpt.
            let best_text = texts
                .iter()
                .max_by(|a, b| {
                    let ea = evaluate_match(plan, "", a);
                    let eb = evaluate_match(plan, "", b);
                    ea.matched_weight.total_cmp(&eb.matched_weight)
                })
                .map(String::as_str)
                .filter(|t| !t.trim().is_empty())
                .or((!seg_summary.is_empty()).then_some(seg_summary))
                .unwrap_or(title_str);

            let excerpt_needles = if eval.matched_needles.is_empty() {
                &plan.needles
            } else {
                &eval.matched_needles
            };
            let excerpt = short_excerpt(best_text, excerpt_needles, RECALL_EXCERPT_CHARS);
            if excerpt.is_empty() {
                continue;
            }

            let last_ms = seg
                .and_then(|s| s.last_at.or(s.closed_at))
                .unwrap_or_else(|| activity(chat));
            let age_ms = (now - last_ms).max(0);
            let is_open_sibling = seg.is_some_and(|s| s.state == SegmentState::Open);
            let coverage = (eval.matched_weight / plan.total_weight).min(1.0);
            let bm25_bonus = if best_bm25 < 0.0 {
                (-best_bm25).min(6.0) * 0.05
            } else {
                0.0
            };
            let score = eval.matched_weight
                * (0.7 + 0.6 * coverage)
                * recency_factor(age_ms, is_open_sibling)
                + bm25_bonus;

            let kind = if let Some(seg) = seg {
                let meta = if seg.state == SegmentState::Open {
                    "open sibling topic".to_string()
                } else {
                    day(seg.last_at.or(seg.closed_at).unwrap_or(seg.opened_at))
                };
                RecallKind::Topic {
                    seq: seg.seq,
                    title: quoted_title(seg),
                    meta,
                    session_id: seg.id.clone(),
                }
            } else {
                let project = chat
                    .space_id
                    .as_deref()
                    .and_then(|id| spaces.iter().find(|s| s.id == id))
                    .map(space_name);
                let when = day(last_ms);
                let meta = match project {
                    Some(proj) => format!("{proj}, {when}"),
                    None => when,
                };
                let title = if title_str.is_empty() {
                    "untitled session".to_string()
                } else {
                    p::clip(title_str, 60)
                };
                RecallKind::Session {
                    title,
                    meta,
                    session_id: chat.id.clone(),
                }
            };

            out.push(RecallCandidate {
                kind,
                excerpt,
                score,
                is_memory: false,
            });
        }
    }
}

/// Score visible Memory subfiles (non-`MEMORY.md`) against `plan`.
fn recall_memory_subfiles(
    subfiles: &[MemorySubfile],
    plan: &QueryPlan,
    now: i64,
    out: &mut Vec<RecallCandidate>,
) {
    for file in subfiles {
        let eval = evaluate_match(plan, &file.display_path, &file.text);
        if !passes_precision_gate(plan, &eval) {
            continue;
        }
        let needles = if eval.matched_needles.is_empty() {
            &plan.needles
        } else {
            &eval.matched_needles
        };
        // Prefer the highest-scoring individual line from the subfile as the excerpt.
        let best_line = file
            .text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .max_by(|a, b| {
                let ea = evaluate_match(plan, "", a);
                let eb = evaluate_match(plan, "", b);
                ea.matched_weight.total_cmp(&eb.matched_weight)
            })
            .unwrap_or(&file.text);
        let excerpt = short_excerpt(best_line, needles, RECALL_EXCERPT_CHARS);
        if excerpt.is_empty() {
            continue;
        }
        let coverage = (eval.matched_weight / plan.total_weight).min(1.0);
        let age_ms = (now - file.updated_at).max(0);
        let recency = if file.updated_at > 0 && age_ms <= 72 * HOUR_MS {
            1.2
        } else {
            1.1
        };
        let score = eval.matched_weight * (0.7 + 0.6 * coverage) * recency;
        out.push(RecallCandidate {
            kind: RecallKind::Memory {
                path: file.display_path.clone(),
            },
            excerpt,
            score,
            is_memory: true,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_greetings_and_commands_skip_recall() {
        for prompt in [
            "",
            "   ",
            "hi",
            "hello!",
            "thanks",
            "ok, sure",
            "你好",
            "在吗",
            "好的，谢谢",
            "继续吧",
            "帮我看看",
            "/compact",
            "/topic next",
        ] {
            assert!(
                extract_query(prompt).is_none(),
                "expected no recall query for {prompt:?}"
            );
        }
    }

    #[test]
    fn extracts_chinese_and_english_high_signal_concepts() {
        let zh = extract_query("帮我看一下上次计费分支热切 Org 的配置和本地试玩问题").unwrap();
        assert!(
            zh.search_terms.iter().any(|t| t == "org"),
            "{:?}",
            zh.search_terms
        );
        assert!(
            zh.search_terms.iter().any(|t| t.contains("计费")),
            "{:?}",
            zh.search_terms
        );

        let en =
            extract_query("Where did we leave off on RegistryRoom deviceId eviction?").unwrap();
        assert!(en.search_terms.iter().any(|t| t == "registryroom"));
        assert!(en.search_terms.iter().any(|t| t == "deviceid"));
        assert!(en.search_terms.iter().any(|t| t == "eviction"));
    }

    #[test]
    fn short_latin_word_boundary_rejects_false_substring() {
        assert!(contains_latin_boundary(
            "hot-switch Org in app",
            "hot-switch org in app",
            "org"
        ));
        assert!(contains_latin_boundary(
            "check orgId field",
            "check orgid field",
            "org"
        ));
        assert!(!contains_latin_boundary(
            "I forgot the milk",
            "i forgot the milk",
            "org"
        ));
        assert!(!contains_latin_boundary(
            "reorganize files",
            "reorganize files",
            "org"
        ));
    }

    #[test]
    fn precision_gate_matches_relevant_and_rejects_unrelated() {
        let plan = extract_query("上次计费分支热切 Org 的本地试玩配置怎么弄").unwrap();
        let relevant = evaluate_match(
            &plan,
            "计费分支热切 Org 实现与本地试玩",
            "在 cypher/billing-and-quotas 上推进桌面端热切 Org 与本地试玩包配置",
        );
        assert!(passes_precision_gate(&plan, &relevant), "{relevant:?}");

        let unrelated = evaluate_match(
            &plan,
            "修复 macOS 图标刷新",
            "图标指纹变化检测与 iconservicesagent 刷新配置",
        );
        assert!(!passes_precision_gate(&plan, &unrelated), "{unrelated:?}");

        let en_plan = extract_query("Why is bot_schedule hitting SIGSEGV on Linux?").unwrap();
        let mem_hit = evaluate_match(
            &en_plan,
            "/workspace/linux-it-sigsegv.md",
            "Linux integration SIGSEGV occurs in bot_schedule under userns sandbox.",
        );
        assert!(passes_precision_gate(&en_plan, &mem_hit), "{mem_hit:?}");

        let mem_miss = evaluate_match(
            &en_plan,
            "/workspace/landing.md",
            "Landing page uses optical-macro layout and WebKit verification.",
        );
        assert!(!passes_precision_gate(&en_plan, &mem_miss), "{mem_miss:?}");

        // Single ordinary English / ALL-CAPS words must NOT pass the precision
        // gate alone, and must not match inside an underscore identifier.
        for (prompt, title, body) in [
            (
                "What changed in billing?",
                "Billing session",
                "billing fixes",
            ),
            ("FETCH the news", "Web session", "FETCH the changelog"),
            (
                "check sibling status",
                "Billing Fix",
                "SECRET_SIBLING_TRANSCRIPT_PAYLOAD_XYZ [hold]",
            ),
        ] {
            if let Some(plan) = extract_query(prompt) {
                let eval = evaluate_match(&plan, title, body);
                assert!(
                    !passes_precision_gate(&plan, &eval),
                    "single ordinary word should not trigger recall for {prompt:?}: {eval:?}"
                );
            }
        }
    }

    #[test]
    fn memory_subfiles_rank_and_respect_budget() {
        let plan = extract_query("Why is bot_schedule hitting SIGSEGV on Linux?").unwrap();
        let subfiles = vec![
            MemorySubfile {
                display_path: "/workspace/linux-it-sigsegv.md".into(),
                text: "# Linux IT SIGSEGV\nInvestigating bot_schedule SIGSEGV crash on Linux runners.\n".into(),
                updated_at: 1000,
            },
            MemorySubfile {
                display_path: "/workspace/unrelated.md".into(),
                text: "Apple icon refresh and Dock restart checklist.\n".into(),
                updated_at: 1000,
            },
        ];
        let mut out = Vec::new();
        recall_memory_subfiles(&subfiles, &plan, 2000, &mut out);
        assert_eq!(out.len(), 1);
        let block = format_recall(&out).unwrap();
        assert!(block.starts_with(RECALL_HEAD), "{block}");
        assert!(block.contains("/workspace/linux-it-sigsegv.md"), "{block}");
        assert!(block.chars().count() <= RECALL_MAX_CHARS, "{block}");
    }
}

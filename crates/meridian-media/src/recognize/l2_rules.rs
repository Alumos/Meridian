//! L2 custom recognition rules (`exclude -> shield -> replace -> episode_offset`)
//! with linear-time `regex` enforcement and LRU-4096 compilation cache (`DOC-08` `I-01`).

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};

use meridian_db::RecognitionRuleRecord;
use moka::sync::Cache;
use regex::Regex;

use crate::error::MediaError;

const REGEX_CACHE_CAPACITY: u64 = 4096;
const FANCY_BACKTRACK_LIMIT: usize = 50_000;

#[derive(Clone)]
enum CompiledMatcher {
    Linear(Regex),
    BoundedFancy(fancy_regex::Regex),
}

impl CompiledMatcher {
    fn is_match(&self, text: &str) -> bool {
        match self {
            Self::Linear(re) => re.is_match(text),
            Self::BoundedFancy(re) => re.is_match(text).unwrap_or(false),
        }
    }

    fn replace_all(&self, text: &str, rep: &str) -> String {
        match self {
            Self::Linear(re) => re.replace_all(text, rep).into_owned(),
            Self::BoundedFancy(re) => re.replace_all(text, rep).into_owned(),
        }
    }
}

/// Result after applying L2 rules to a raw media filename.
#[derive(Debug, Clone)]
pub struct RuleApplicationResult {
    pub excluded: bool,
    pub excluded_by: Option<String>,
    pub transformed_name: String,
    pub episode_offset: i32,
    pub offset_season_scope: Option<i32>,
    pub applied_rules: Vec<String>,
}

/// Thread-safe L2 rule evaluation engine backed by an LRU-4096 regex cache.
#[derive(Clone)]
pub struct RecognitionRuleEngine {
    cache: Cache<(u64, String), CompiledMatcher>,
}

impl Default for RecognitionRuleEngine {
    fn default() -> Self {
        Self::new()
    }
}

impl RecognitionRuleEngine {
    /// Creates an engine holding up to 4096 compiled rule matchers.
    #[must_use]
    pub fn new() -> Self {
        Self {
            cache: Cache::new(REGEX_CACHE_CAPACITY),
        }
    }

    /// Evaluates enabled rules strictly in `exclude -> shield -> replace -> episode_offset` order.
    pub fn apply(
        &self,
        raw_name: &str,
        rules: &[RecognitionRuleRecord],
    ) -> Result<RuleApplicationResult, MediaError> {
        let mut working = raw_name.to_owned();
        let mut applied_rules = Vec::new();
        let mut episode_offset = 0_i32;
        let mut offset_season_scope = None;

        for stage in ["exclude", "shield", "replace", "episode_offset"] {
            for rule in rules.iter().filter(|r| r.enabled && r.rule_stage == stage) {
                let matcher = self.compile_cached(rule)?;
                match stage {
                    "exclude" => {
                        if matcher.is_match(&working) {
                            applied_rules.push(rule.name.clone());
                            return Ok(RuleApplicationResult {
                                excluded: true,
                                excluded_by: Some(rule.name.clone()),
                                transformed_name: working,
                                episode_offset: 0,
                                offset_season_scope: None,
                                applied_rules,
                            });
                        }
                    }
                    "shield" => {
                        let next = matcher.replace_all(&working, " ");
                        if next != working {
                            working = next;
                            applied_rules.push(rule.name.clone());
                        }
                    }
                    "replace" => {
                        let rep = rule.replacement.as_deref().unwrap_or("");
                        let next = matcher.replace_all(&working, rep);
                        if next != working {
                            working = next;
                            applied_rules.push(rule.name.clone());
                        }
                    }
                    "episode_offset" => {
                        if matcher.is_match(&working)
                            && let Some(delta) = rule.episode_offset
                        {
                            episode_offset = episode_offset.saturating_add(delta);
                            if rule.season_scope.is_some() {
                                offset_season_scope = rule.season_scope;
                            }
                            applied_rules.push(rule.name.clone());
                        }
                    }
                    _ => {}
                }
            }
        }

        Ok(RuleApplicationResult {
            excluded: false,
            excluded_by: None,
            transformed_name: working.trim().to_owned(),
            episode_offset,
            offset_season_scope,
            applied_rules,
        })
    }

    fn compile_cached(&self, rule: &RecognitionRuleRecord) -> Result<CompiledMatcher, MediaError> {
        let mut hasher = DefaultHasher::new();
        rule.pattern.hash(&mut hasher);
        rule.uses_lookaround.hash(&mut hasher);
        let key = (hasher.finish(), rule.pattern.clone());
        if let Some(hit) = self.cache.get(&key) {
            return Ok(hit);
        }

        let compiled = compile_matcher(&rule.pattern, rule.uses_lookaround)?;
        self.cache.insert(key, compiled.clone());
        Ok(compiled)
    }
}

/// Validates a custom regex pattern before persisting to the database (`I-01`).
pub fn validate_rule_pattern(pattern: &str, uses_lookaround: bool) -> Result<(), MediaError> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(MediaError::InvalidRecognitionRule {
            pattern: pattern.to_owned(),
            reason: "正则表达式不能为空".to_owned(),
        });
    }
    compile_matcher(trimmed, uses_lookaround).map(|_| ())
}

fn compile_matcher(pattern: &str, uses_lookaround: bool) -> Result<CompiledMatcher, MediaError> {
    if !uses_lookaround {
        match Regex::new(pattern) {
            Ok(re) => return Ok(CompiledMatcher::Linear(re)),
            Err(err) => {
                // Only fall back to bounded fancy-regex when pattern actually uses lookaround/backref features
                // and caller did not explicitly flag it; otherwise reject invalid regex cleanly.
                let err_msg = err.to_string();
                let maybe_fancy = err_msg.contains("look-around")
                    || err_msg.contains("backreference")
                    || pattern.contains("(?=")
                    || pattern.contains("(?!")
                    || pattern.contains("(?<=")
                    || pattern.contains("(?<!");
                if !maybe_fancy {
                    return Err(MediaError::InvalidRecognitionRule {
                        pattern: pattern.to_owned(),
                        reason: err_msg,
                    });
                }
            }
        }
    }

    let fancy = fancy_regex::RegexBuilder::new(pattern)
        .backtrack_limit(FANCY_BACKTRACK_LIMIT)
        .build()
        .map_err(|err| MediaError::InvalidRecognitionRule {
            pattern: pattern.to_owned(),
            reason: err.to_string(),
        })?;
    Ok(CompiledMatcher::BoundedFancy(fancy))
}

#[cfg(test)]
mod tests {
    use time::OffsetDateTime;
    use uuid::Uuid;

    use super::*;

    fn mk_rule(
        stage: &str,
        pattern: &str,
        replacement: Option<&str>,
        offset: Option<i32>,
        lookaround: bool,
    ) -> RecognitionRuleRecord {
        RecognitionRuleRecord {
            id: Uuid::now_v7(),
            name: format!("{stage}-rule"),
            rule_stage: stage.to_owned(),
            pattern: pattern.to_owned(),
            replacement: replacement.map(str::to_owned),
            episode_offset: offset,
            season_scope: Some(2),
            uses_lookaround: lookaround,
            priority: 10,
            enabled: true,
            created_at: OffsetDateTime::UNIX_EPOCH,
            updated_at: OffsetDateTime::UNIX_EPOCH,
        }
    }

    #[test]
    fn rule_pipeline_executes_stages_and_guards_redos() {
        let engine = RecognitionRuleEngine::new();
        let rules = vec![
            mk_rule("shield", r"【更多资源加TG群\d+】", None, None, false),
            mk_rule("replace", r"银翼2049", Some("银翼杀手2049"), None, false),
            mk_rule("episode_offset", r"Frieren", None, Some(-28), false),
        ];

        let out = engine
            .apply("【更多资源加TG群998】银翼2049.Frieren.E29.mkv", &rules)
            .expect("apply rules");
        assert!(!out.excluded);
        assert_eq!(out.transformed_name, "银翼杀手2049.Frieren.E29.mkv");
        assert_eq!(out.episode_offset, -28);
        assert_eq!(out.offset_season_scope, Some(2));
        assert_eq!(out.applied_rules.len(), 3);

        // Lookaround bounded regex succeeds safely
        let la_rule = mk_rule("shield", r"(?<=\[)AD-\d+(?=\])", None, None, true);
        let out_la = engine
            .apply("[AD-102]Movie.2024.mkv", &[la_rule])
            .expect("lookaround");
        assert_eq!(out_la.transformed_name, "[ ]Movie.2024.mkv");

        // Invalid syntax fails eagerly
        assert!(validate_rule_pattern("[unclosed", false).is_err());
    }
}

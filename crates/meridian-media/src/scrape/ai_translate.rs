//! Structured JSON `OpenAI` metadata localization helper for translating missing Simplified Chinese
//! titles, taglines, synopses, cast/character names, seasons, and episode summaries (`DOC-08` §2.4).

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use uuid::Uuid;

use crate::error::MediaError;
use crate::recognize::ai_fallback::{AiRecognitionConfig, OpenAiClient};
use crate::scrape::tmdb::{ScrapedEpisode, ScrapedMediaDetails};

/// Cast member payload submitted to the structured metadata translation prompt.
#[derive(Debug, Clone, Serialize)]
pub struct TranslationCastInput {
    pub index: usize,
    pub name: String,
    pub character: Option<String>,
}

/// Season payload submitted to the structured metadata translation prompt.
#[derive(Debug, Clone, Serialize)]
pub struct TranslationSeasonInput {
    pub season_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
}

/// Episode payload submitted to the structured metadata translation prompt.
#[derive(Debug, Clone, Serialize)]
pub struct TranslationEpisodeInput {
    pub season_number: i32,
    pub episode_number: i32,
    pub title: Option<String>,
    pub overview: Option<String>,
}

/// Batched translation payload containing only fields missing Simplified Chinese localization.
#[derive(Debug, Clone, Serialize)]
pub struct MetadataTranslationRequest {
    pub media_kind: String,
    pub context_title: String,
    pub original_title: Option<String>,
    pub release_year: Option<i16>,
    pub title: Option<String>,
    pub tagline: Option<String>,
    pub overview: Option<String>,
    pub cast: Vec<TranslationCastInput>,
    pub seasons: Vec<TranslationSeasonInput>,
    pub episodes: Vec<TranslationEpisodeInput>,
}

impl MetadataTranslationRequest {
    /// Returns `true` when every translatable slot is empty and no upstream LLM call is needed.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.title.is_none()
            && self.tagline.is_none()
            && self.overview.is_none()
            && self.cast.is_empty()
            && self.seasons.is_empty()
            && self.episodes.is_empty()
    }

    /// Reuses this request's work context to translate a follow-up batch of episodes alone.
    #[must_use]
    pub fn episodes_only(&self, episodes: Vec<TranslationEpisodeInput>) -> Self {
        Self {
            media_kind: self.media_kind.clone(),
            context_title: self.context_title.clone(),
            original_title: self.original_title.clone(),
            release_year: self.release_year,
            title: None,
            tagline: None,
            overview: None,
            cast: Vec::new(),
            seasons: Vec::new(),
            episodes,
        }
    }
}

/// Localized cast item returned in structured JSON from the LLM.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TranslatedCastItem {
    #[serde(default)]
    pub index: usize,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub character: Option<String>,
}

/// Localized season item returned in structured JSON from the LLM.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TranslatedSeasonItem {
    #[serde(default)]
    pub season_number: i32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

/// Localized episode item returned in structured JSON from the LLM.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct TranslatedEpisodeItem {
    #[serde(default)]
    pub season_number: i32,
    #[serde(default)]
    pub episode_number: i32,
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
}

/// Strict structured JSON output returned by the `OpenAI` metadata localization prompt.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct MetadataTranslationOutput {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub tagline: Option<String>,
    #[serde(default)]
    pub overview: Option<String>,
    #[serde(default)]
    pub cast: Vec<TranslatedCastItem>,
    #[serde(default)]
    pub seasons: Vec<TranslatedSeasonItem>,
    #[serde(default)]
    pub episodes: Vec<TranslatedEpisodeItem>,
}

/// Summary report returned after translating an indexed library item with AI.
#[derive(Debug, Clone, Serialize)]
pub struct AiTranslateMediaReport {
    pub media_item_id: Uuid,
    pub model: String,
    pub translated_title: bool,
    pub translated_overview: bool,
    pub translated_tagline: bool,
    pub translated_cast_count: usize,
    pub translated_season_count: usize,
    pub translated_episode_count: usize,
    pub message: String,
}

const METADATA_TRANSLATION_SYSTEM_PROMPT: &str = r#"你是专业的影视资料库中文本地化（简体中文）与演职员译名编辑专家。
你的任务是将输入的影视元数据（仅翻译非空待翻译字段）精准、流畅地本地化为符合中国大陆观影习惯的标准简体中文，并严格输出单个 JSON 对象。

严格规范：
1. 只翻译输入 JSON 中实际提供了待译文本的字段；输入为 null 或空数组的字段，输出必须同样保持 null 或空数组，严禁凭空捏造或自行脑补未给出的剧情、人物或分集信息。
2. title：采用中国大陆通行的官方译名或豆瓣/IMDb 标准中文译名；不要加书名号《》、年份或任何括号说明。
3. tagline / overview：准确忠实原意，文风自然流畅，适合影院简介展示；不要附带“注：”“翻译如下”等额外说明；专有名词缩写（如 FBI、CIA、AI、NASA、IMAX）保留英文大写。
4. cast：必须原样保留每条输入给出的 `index`；演员姓名 `name` 使用华语媒体通行音译并以中文间隔号 `·` 分隔（如“丹尼斯·维伦纽瓦”），日韩人名使用标准中文汉字译名；若输入提供了角色名 `character`，同步翻为中文（若原角色为 null 则保持 null）。
5. seasons / episodes：必须原样保留每条输入给出的 `season_number` 与 `episode_number`；如 `"Season 1"` 译为 `"第 1 季"`，分集标题与简介用简洁自然的简体中文表达，勿留未翻译前缀。
6. 只输出纯 JSON 对象，绝不输出 markdown 代码块、注释或解释文字，字段结构严格如下：
{
  "title": string | null,
  "tagline": string | null,
  "overview": string | null,
  "cast": [{ "index": number, "name": string | null, "character": string | null }],
  "seasons": [{ "season_number": number, "title": string | null, "overview": string | null }],
  "episodes": [{ "season_number": number, "episode_number": number, "title": string | null, "overview": string | null }]
}"#;

/// Returns `true` when `text` contains foreign letters requiring Simplified Chinese localization.
#[must_use]
pub fn needs_chinese_translation(text: &str) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return false;
    }

    let mut has_han = false;
    let mut has_foreign_script = false;

    for ch in trimmed.chars() {
        if matches!(ch, '\u{3040}'..='\u{309F}' | '\u{30A0}'..='\u{30FF}' | '\u{AC00}'..='\u{D7AF}')
        {
            // Japanese Kana or Korean Hangul always warrants Chinese translation.
            return true;
        }
        if matches!(ch, '\u{4E00}'..='\u{9FFF}' | '\u{3400}'..='\u{4DBF}') {
            has_han = true;
        } else if ch.is_alphabetic() {
            has_foreign_script = true;
        }
    }

    if has_han {
        return false;
    }
    has_foreign_script
}

impl OpenAiClient {
    /// Translates a batch of missing-Chinese metadata fields using the structured JSON localization prompt.
    pub async fn translate_metadata_batch(
        &self,
        model: &str,
        reasoning_effort: &str,
        req: &MetadataTranslationRequest,
    ) -> Result<MetadataTranslationOutput, MediaError> {
        let clean_model = model.trim();
        if clean_model.is_empty() {
            return Err(MediaError::AiNotConfigured(
                "尚未在系统设置中选定 AI 模型".to_owned(),
            ));
        }
        if req.is_empty() {
            return Ok(MetadataTranslationOutput::default());
        }

        let payload_json = serde_json::to_string_pretty(&json!({
            "media_kind": req.media_kind,
            "context_title": req.context_title,
            "original_title": req.original_title,
            "release_year": req.release_year,
            "to_translate": {
                "title": req.title,
                "tagline": req.tagline,
                "overview": req.overview,
                "cast": req.cast,
                "seasons": req.seasons,
                "episodes": req.episodes,
            }
        }))
        .map_err(|err| MediaError::AiRequest(err.to_string()))?;

        let user_prompt = format!(
            "请按 system 提示中的严格 JSON 规范，翻译下面 `to_translate` 中的非空字段：\n{payload_json}"
        );

        let (raw, _) = self
            .chat_completion_json(
                clean_model,
                reasoning_effort,
                METADATA_TRANSLATION_SYSTEM_PROMPT,
                &user_prompt,
            )
            .await?;

        parse_translation_output_json(&raw)
    }
}

/// Parses structured translation JSON, tolerating `<think>` blocks and markdown fences.
pub fn parse_translation_output_json(raw: &str) -> Result<MetadataTranslationOutput, MediaError> {
    crate::recognize::ai_fallback::parse_llm_json(raw, "AI 翻译响应未能解析为预期 JSON 结构")
}

/// Translates whatever is not Chinese yet in a work and in `episodes` (typically one season).
/// Episodes go in chunks of [`EPISODES_PER_REQUEST`]; the work's own fields ride along with
/// the first request.
pub async fn translate_work_if_needed(
    client: &OpenAiClient,
    cfg: &AiRecognitionConfig,
    details: &mut ScrapedMediaDetails,
    episodes: &mut [ScrapedEpisode],
) -> Result<(), MediaError> {
    let pending: Vec<TranslationEpisodeInput> = episodes
        .iter()
        .filter_map(episode_translation_input)
        .collect();
    let mut chunks = pending.chunks(EPISODES_PER_REQUEST);
    let mut req =
        build_scraped_translation_request(cfg, details, chunks.next().unwrap_or_default().to_vec());
    loop {
        if !req.is_empty() {
            let translated = client
                .translate_metadata_batch(&cfg.model, &cfg.reasoning_effort, &req)
                .await?;
            apply_translation_to_scraped(details, episodes, &req, &translated);
        }
        let Some(chunk) = chunks.next() else {
            return Ok(());
        };
        req = episodes_only_request(details, chunk.to_vec());
    }
}

/// Most episodes sent in one translation request, so that each reply stays short.
const EPISODES_PER_REQUEST: usize = 30;

/// The parts of `ep` that are not Chinese yet, if any.
fn episode_translation_input(ep: &ScrapedEpisode) -> Option<TranslationEpisodeInput> {
    let title = ep
        .name
        .as_deref()
        .filter(|t| needs_chinese_translation(t))
        .map(str::to_owned);
    let overview = ep
        .overview
        .as_deref()
        .filter(|o| needs_chinese_translation(o))
        .map(str::to_owned);
    (title.is_some() || overview.is_some()).then_some(TranslationEpisodeInput {
        season_number: ep.season_number,
        episode_number: ep.episode_number,
        title,
        overview,
    })
}

/// A request for `episodes` alone, with the work named for context.
fn episodes_only_request(
    details: &ScrapedMediaDetails,
    episodes: Vec<TranslationEpisodeInput>,
) -> MetadataTranslationRequest {
    MetadataTranslationRequest {
        media_kind: details.media_kind.clone(),
        context_title: details.title.clone(),
        original_title: details.original_title.clone(),
        release_year: details.release_year.and_then(|y| i16::try_from(y).ok()),
        title: None,
        tagline: None,
        overview: None,
        cast: Vec::new(),
        seasons: Vec::new(),
        episodes,
    }
}

fn build_scraped_translation_request(
    cfg: &AiRecognitionConfig,
    details: &ScrapedMediaDetails,
    episodes: Vec<TranslationEpisodeInput>,
) -> MetadataTranslationRequest {
    let title = needs_chinese_translation(&details.title).then(|| details.title.clone());
    let overview = details
        .overview
        .as_deref()
        .filter(|s| needs_chinese_translation(s))
        .map(str::to_owned);
    let tagline = details
        .metadata_json
        .get("tagline")
        .and_then(Value::as_str)
        .filter(|s| needs_chinese_translation(s))
        .map(str::to_owned);

    let cast = if cfg.translate_cast_names {
        collect_cast_translation_inputs(details.metadata_json.get("cast"), false)
    } else {
        Vec::new()
    };

    let seasons: Vec<TranslationSeasonInput> = details
        .seasons
        .iter()
        .filter_map(|s| {
            let s_title = s
                .name
                .as_deref()
                .filter(|t| needs_chinese_translation(t))
                .map(str::to_owned);
            let s_overview = s
                .overview
                .as_deref()
                .filter(|o| needs_chinese_translation(o))
                .map(str::to_owned);
            (s_title.is_some() || s_overview.is_some()).then_some(TranslationSeasonInput {
                season_number: s.season_number,
                title: s_title,
                overview: s_overview,
            })
        })
        .collect();

    MetadataTranslationRequest {
        title,
        tagline,
        overview,
        cast,
        seasons,
        ..episodes_only_request(details, episodes)
    }
}

/// Extracts translatable entries from `metadata_json["cast"]`.
#[must_use]
pub fn collect_cast_translation_inputs(
    cast_val: Option<&Value>,
    force: bool,
) -> Vec<TranslationCastInput> {
    let Some(arr) = cast_val.and_then(Value::as_array) else {
        return Vec::new();
    };
    arr.iter()
        .enumerate()
        .filter_map(|(index, entry)| {
            let name = entry.get("name").and_then(Value::as_str)?.trim();
            if name.is_empty() {
                return None;
            }
            let character = entry
                .get("character")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty());
            let name_needs = force || needs_chinese_translation(name);
            let char_needs = character.is_some_and(|c| force || needs_chinese_translation(c));
            (name_needs || char_needs).then(|| TranslationCastInput {
                index,
                name: name.to_owned(),
                character: character.filter(|_| char_needs).map(str::to_owned),
            })
        })
        .collect()
}

/// Applies localized `tagline` and `cast` translations onto a cloned `metadata_json` without touching avatars or IDs.
pub fn merge_translated_metadata_json(
    metadata_json: &mut Value,
    req_tagline: bool,
    translated: &MetadataTranslationOutput,
    requested_cast: &[TranslationCastInput],
) -> (bool, usize) {
    let mut tagline_updated = false;
    let mut cast_updated = 0_usize;

    let Some(root) = metadata_json.as_object_mut() else {
        return (false, 0);
    };

    if req_tagline && let Some(tag) = clean_opt(translated.tagline.as_deref()) {
        root.insert("tagline".to_owned(), Value::String(tag));
        tagline_updated = true;
    }

    if let Some(arr) = root.get_mut("cast").and_then(Value::as_array_mut) {
        for item in &translated.cast {
            let Some(req_item) = requested_cast.iter().find(|r| r.index == item.index) else {
                continue;
            };
            let Some(obj) = arr.get_mut(item.index).and_then(Value::as_object_mut) else {
                continue;
            };
            let mut touched = false;
            if let Some(new_name) = clean_opt(item.name.as_deref()) {
                obj.insert("name".to_owned(), Value::String(new_name));
                touched = true;
            }
            if req_item.character.is_some()
                && let Some(new_char) = clean_opt(item.character.as_deref())
            {
                obj.insert("character".to_owned(), Value::String(new_char));
                touched = true;
            }
            if touched {
                cast_updated += 1;
            }
        }
    }

    (tagline_updated, cast_updated)
}

fn apply_translation_to_scraped(
    details: &mut ScrapedMediaDetails,
    episodes: &mut [ScrapedEpisode],
    req: &MetadataTranslationRequest,
    out: &MetadataTranslationOutput,
) {
    if req.title.is_some()
        && let Some(new_title) = clean_opt(out.title.as_deref())
    {
        details.title = new_title;
    }
    if req.overview.is_some()
        && let Some(new_overview) = clean_opt(out.overview.as_deref())
    {
        details.overview = Some(new_overview);
    }

    merge_translated_metadata_json(
        &mut details.metadata_json,
        req.tagline.is_some(),
        out,
        &req.cast,
    );

    // Keep ScrapedCastMember list synchronized with localized metadata_json["cast"].
    if let Some(arr) = details.metadata_json.get("cast").and_then(Value::as_array) {
        for (idx, entry) in arr.iter().enumerate() {
            if let Some(member) = details.cast.get_mut(idx) {
                if let Some(name) = entry.get("name").and_then(Value::as_str) {
                    name.clone_into(&mut member.name);
                }
                if let Some(character) = entry.get("character").and_then(Value::as_str) {
                    member.character = Some(character.to_owned());
                }
            }
        }
    }

    for tr_s in &out.seasons {
        if let Some(season) = details
            .seasons
            .iter_mut()
            .find(|s| s.season_number == tr_s.season_number)
        {
            if let Some(t) = clean_opt(tr_s.title.as_deref())
                && season
                    .name
                    .as_deref()
                    .is_some_and(needs_chinese_translation)
            {
                season.name = Some(t);
            }
            if let Some(o) = clean_opt(tr_s.overview.as_deref())
                && season
                    .overview
                    .as_deref()
                    .is_some_and(needs_chinese_translation)
            {
                season.overview = Some(o);
            }
        }
    }

    for tr_e in &out.episodes {
        let Some(ep) = episodes.iter_mut().find(|e| {
            e.season_number == tr_e.season_number && e.episode_number == tr_e.episode_number
        }) else {
            continue;
        };
        if let Some(t) = clean_opt(tr_e.title.as_deref())
            && ep.name.as_deref().is_some_and(needs_chinese_translation)
        {
            ep.name = Some(t);
        }
        if let Some(o) = clean_opt(tr_e.overview.as_deref())
            && ep
                .overview
                .as_deref()
                .is_some_and(needs_chinese_translation)
        {
            ep.overview = Some(o);
        }
    }
}

/// Trims optional text and rejects `"null"` / empty strings.
#[must_use]
pub fn clean_opt(raw: Option<&str>) -> Option<String> {
    raw.map(str::trim)
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
        .map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    use super::*;

    #[test]
    fn detects_non_chinese_japanese_korean_and_existing_chinese() {
        assert!(!needs_chinese_translation(""));
        assert!(!needs_chinese_translation("1917"));
        assert!(!needs_chinese_translation("克里姆林宫的魔术师"));
        assert!(!needs_chinese_translation("主角被 FBI 追查的惊险故事"));
        assert!(needs_chinese_translation("Paul Dano"));
        assert!(needs_chinese_translation(
            "A young man caught in Cold War Moscow."
        ));
        assert!(needs_chinese_translation("進撃の巨人"));
        assert!(needs_chinese_translation("기생충"));
    }

    #[tokio::test]
    async fn translates_missing_chinese_metadata_with_structured_json_and_strips_think() {
        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{
                    "message": {
                        "content": "<think>Localizing cast & overview</think>\n```json\n{\"title\":\"克里姆林宫的魔术师\",\"tagline\":\"权力的幕后操纵者\",\"overview\":\"讲述冷战时期风云诡谲的政治顾问故事。\",\"cast\":[{\"index\":0,\"name\":\"保罗·达诺\",\"character\":\"瓦季姆\"}],\"seasons\":[],\"episodes\":[]}\n```"
                    }
                }]
            })))
            .mount(&server)
            .await;

        let client = OpenAiClient::new("sk-test", &server.uri(), 15).expect("client");
        let cfg = AiRecognitionConfig {
            enabled: true,
            base_url: server.uri(),
            model: "gpt-5-mini".to_owned(),
            reasoning_effort: "low".to_owned(),
            min_confidence: 0.75,
            timeout_secs: 30,
            auto_translate_metadata: true,
            translate_cast_names: true,
        };

        let mut details = ScrapedMediaDetails {
            media_source: "tmdb".to_owned(),
            media_external_id: "12345".to_owned(),
            tmdb_id: 12345,
            media_kind: "movie".to_owned(),
            title: "The Wizard of the Kremlin".to_owned(),
            original_title: Some("Le Mage du Kremlin".to_owned()),
            release_year: Some(2026),
            content_rating: None,
            overview: Some("A political advisor navigates Moscow power.".to_owned()),
            poster_path: None,
            poster_url: None,
            backdrop_path: None,
            backdrop_url: None,
            logo_path: None,
            logo_url: None,
            origin_countries: vec!["FR".to_owned()],
            genre_ids: vec![18],
            rating_tmdb: Some(7.4),
            imdb_id: None,
            status: Some("Released".to_owned()),
            is_returning: false,
            seasons: Vec::new(),
            cast: vec![crate::scrape::tmdb::ScrapedCastMember {
                id: 17142,
                name: "Paul Dano".to_owned(),
                character: Some("Vadim".to_owned()),
                profile_path: Some("/paul.jpg".to_owned()),
                profile_url: None,
                order: 0,
            }],
            metadata_json: json!({
                "genres": ["剧情"],
                "tagline": "Behind every throne",
                "cast": [{
                    "id": 17142,
                    "name": "Paul Dano",
                    "character": "Vadim",
                    "profile_path": "/paul.jpg"
                }]
            }),
        };

        translate_work_if_needed(&client, &cfg, &mut details, &mut [])
            .await
            .expect("translate succeeds");

        assert_eq!(details.title, "克里姆林宫的魔术师");
        assert_eq!(
            details.overview.as_deref(),
            Some("讲述冷战时期风云诡谲的政治顾问故事。")
        );
        assert_eq!(
            details.metadata_json["tagline"].as_str(),
            Some("权力的幕后操纵者")
        );
        assert_eq!(
            details.metadata_json["cast"][0]["name"].as_str(),
            Some("保罗·达诺")
        );
        assert_eq!(
            details.metadata_json["cast"][0]["character"].as_str(),
            Some("瓦季姆")
        );
        assert_eq!(
            details.metadata_json["cast"][0]["profile_path"].as_str(),
            Some("/paul.jpg")
        );
        assert_eq!(details.cast[0].name, "保罗·达诺");
    }

    #[tokio::test]
    async fn translates_a_season_in_chunks_and_skips_chinese_episodes() {
        let episode = |n: i32, name: &str| ScrapedEpisode {
            season_number: 1,
            episode_number: n,
            name: Some(name.to_owned()),
            overview: None,
            air_date: None,
            runtime_sec: None,
            still_path: None,
            still_url: None,
        };
        let mut episodes: Vec<ScrapedEpisode> = (1..=35)
            .map(|n| match n {
                1 => episode(n, "风起天南"),
                2 => episode(n, "七玄门"),
                _ => episode(n, &format!("Episode {n}")),
            })
            .collect();
        let reply: Vec<Value> = (1..=35)
            .map(
                |n| json!({ "season_number": 1, "episode_number": n, "title": format!("第{n}集") }),
            )
            .collect();
        let content = json!({ "seasons": [], "episodes": reply, "cast": [] }).to_string();

        let server = MockServer::start().await;
        Mock::given(method("POST"))
            .and(path("/v1/chat/completions"))
            .respond_with(ResponseTemplate::new(200).set_body_json(json!({
                "choices": [{ "message": { "content": content } }]
            })))
            .expect(2)
            .mount(&server)
            .await;

        let client = OpenAiClient::new("sk-test", &server.uri(), 15).expect("client");
        let cfg = AiRecognitionConfig {
            enabled: true,
            base_url: server.uri(),
            model: "gpt-5-mini".to_owned(),
            reasoning_effort: "low".to_owned(),
            min_confidence: 0.75,
            timeout_secs: 30,
            auto_translate_metadata: true,
            translate_cast_names: false,
        };
        let mut details = ScrapedMediaDetails {
            media_source: "tmdb".to_owned(),
            media_external_id: "106449".to_owned(),
            tmdb_id: 106_449,
            media_kind: "tv".to_owned(),
            title: "凡人修仙传".to_owned(),
            original_title: Some("凡人修仙传".to_owned()),
            release_year: Some(2020),
            content_rating: None,
            overview: Some("韩立踏上修仙之路。".to_owned()),
            poster_path: None,
            poster_url: None,
            backdrop_path: None,
            backdrop_url: None,
            logo_path: None,
            logo_url: None,
            origin_countries: vec!["CN".to_owned()],
            genre_ids: vec![16],
            rating_tmdb: None,
            imdb_id: None,
            status: None,
            is_returning: true,
            seasons: Vec::new(),
            cast: Vec::new(),
            metadata_json: json!({}),
        };

        translate_work_if_needed(&client, &cfg, &mut details, &mut episodes)
            .await
            .expect("translate succeeds");

        assert_eq!(episodes[0].name.as_deref(), Some("风起天南"));
        assert_eq!(episodes[1].name.as_deref(), Some("七玄门"));
        assert_eq!(episodes[2].name.as_deref(), Some("第3集"));
        assert_eq!(episodes[34].name.as_deref(), Some("第35集"));
    }
}

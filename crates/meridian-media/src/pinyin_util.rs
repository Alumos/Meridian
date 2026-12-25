//! Lightweight Chinese-to-pinyin conversion with polyphone corrections for media titles (`DOC-08` §2.4).

use pinyin::ToPinyin;

const POLYPHONE_OVERRIDES: &[(&str, &str, &str)] = &[
    ("重庆", "cq", "chongqing"),
    ("行尸走肉", "xszr", "xingshizourou"),
    ("长津湖", "cjh", "changjinhu"),
    ("长安", "ca", "changan"),
    ("长城", "cc", "changcheng"),
    ("音乐", "yy", "yinyue"),
    ("乐队", "yd", "yuedui"),
    ("快乐", "kl", "kuaile"),
    ("重返", "cf", "chongfan"),
    ("重生", "cs", "chongsheng"),
    ("重案", "za", "zhongan"),
    ("朝阳", "cy", "chaoyang"),
    ("王朝", "wc", "wangchao"),
    ("藏海", "zh", "zanghai"),
    ("宝藏", "bz", "baozang"),
    ("隐藏", "yc", "yincang"),
    ("哪吒", "nz", "nezha"),
    ("单田芳", "stf", "shantianfang"),
    ("秘史", "ms", "mishi"),
    ("秘境", "mj", "mijing"),
    ("便宜", "py", "pianyi"),
    ("调音师", "tys", "tiaoyinshi"),
    ("无间道", "wjd", "wujiandao"),
    ("大话西游", "dhxy", "dahuaxiyou"),
    ("繁花", "fh", "fanhua"),
    ("甄嬛传", "zhz", "zhenhuanzhuan"),
    ("琅琊榜", "lyb", "langyabang"),
];

/// Produces `(pinyin_initials, pinyin_full)` suitable for `PostgreSQL` `pg_trgm` `search_text` indexing.
#[must_use]
pub fn to_search_pinyin(title: &str) -> (String, String) {
    let mut normalized = title.to_string();
    let mut initials = String::new();
    let mut full = String::new();
    for &(phrase, phrase_initials, reading) in POLYPHONE_OVERRIDES {
        if normalized.contains(phrase) {
            initials.push_str(phrase_initials);
            full.push_str(reading);
            normalized = normalized.replace(phrase, " ");
        }
    }

    let mut ascii_run = String::new();
    let flush_ascii = |run: &mut String, init: &mut String, f: &mut String| {
        if let Some(first) = run.chars().next() {
            init.push(first.to_ascii_lowercase());
            f.push_str(&run.to_ascii_lowercase());
        }
        run.clear();
    };

    for ch in normalized.chars() {
        if ch.is_ascii_alphanumeric() {
            ascii_run.push(ch);
            continue;
        }
        flush_ascii(&mut ascii_run, &mut initials, &mut full);

        if let Some(py) = ch.to_pinyin() {
            let plain = py.plain();
            if let Some(first) = plain.chars().next() {
                initials.push(first);
            }
            full.push_str(plain);
        }
    }
    flush_ascii(&mut ascii_run, &mut initials, &mut full);

    (initials, full)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_polyphone_aware_pinyin_search_tokens() {
        let (init1, full1) = to_search_pinyin("重庆森林");
        assert_eq!(init1, "cqsl");
        assert_eq!(full1, "chongqingsenlin");

        let (init2, full2) = to_search_pinyin("行尸走肉");
        assert_eq!(init2, "xszr");
        assert_eq!(full2, "xingshizourou");

        let (init3, full3) = to_search_pinyin("沙丘2 Dune");
        assert!(init3.contains("sq2d"));
        assert!(full3.contains("shaqiu2dune"));
    }
}

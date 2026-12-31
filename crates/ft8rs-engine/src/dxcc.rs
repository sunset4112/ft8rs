//! Embedded CTY.DAT DXCC country/entity lookup and FT8 callsign/grid extraction.

use std::collections::HashMap;
use std::sync::OnceLock;

const EMBEDDED_CTY_DAT: &str = include_str!("../assets/cty.dat");

static GLOBAL_DXCC: OnceLock<DxccLookup> = OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DxccEntry {
    pub country: String,
    pub country_zh: String,
    pub continent: String,
    pub cq_zone: u8,
    pub itu_zone: u8,
}

pub struct DxccLookup {
    prefixes: HashMap<String, DxccEntry>,
    exact_calls: HashMap<String, DxccEntry>,
    entity_count: usize,
}

impl DxccLookup {
    /// Lazily parsed global DXCC database backed by the embedded `cty.dat`.
    pub fn global() -> &'static Self {
        GLOBAL_DXCC.get_or_init(|| Self::from_cty_str(EMBEDDED_CTY_DAT))
    }

    pub fn from_cty_str(content: &str) -> Self {
        let mut prefixes = HashMap::new();
        let mut exact_calls = HashMap::new();
        let mut entity_count = 0usize;

        let mut base_entry: Option<DxccEntry> = None;
        let mut alias_buf = String::new();

        for raw_line in content.lines() {
            let line = raw_line.trim_end_matches('\r');
            if line.trim().is_empty() {
                continue;
            }
            let starts_with_ws = raw_line
                .chars()
                .next()
                .is_some_and(char::is_whitespace);
            if !starts_with_ws && line.contains(':') {
                let parts: Vec<&str> = line.split(':').map(str::trim).collect();
                if parts.len() >= 8 {
                    let name = parts[0].to_owned();
                    let cq_zone = parts[1].parse::<u8>().unwrap_or(0);
                    let itu_zone = parts[2].parse::<u8>().unwrap_or(0);
                    let continent = parts[3].to_ascii_uppercase();
                    let primary = parts[7].trim_start_matches('*').trim().to_ascii_uppercase();
                    let country_zh = entity_zh(&name).to_owned();
                    let entry = DxccEntry {
                        country: name,
                        country_zh,
                        continent,
                        cq_zone,
                        itu_zone,
                    };
                    entity_count += 1;
                    if !primary.is_empty() {
                        prefixes.entry(primary).or_insert_with(|| entry.clone());
                    }
                    base_entry = Some(entry);
                    alias_buf.clear();
                    continue;
                }
            }

            if let Some(entry) = base_entry.as_ref() {
                alias_buf.push_str(line);
                if line.contains(';') {
                    flush_aliases(entry, &alias_buf, &mut prefixes, &mut exact_calls);
                    alias_buf.clear();
                    base_entry = None;
                }
            }
        }

        Self {
            prefixes,
            exact_calls,
            entity_count,
        }
    }

    pub fn entity_count(&self) -> usize {
        self.entity_count
    }

    fn match_simple(&self, token: &str) -> Option<&DxccEntry> {
        if token.is_empty() {
            return None;
        }
        if let Some(exact) = self.exact_calls.get(token) {
            return Some(exact);
        }
        for len in (1..=token.len()).rev() {
            if !token.is_char_boundary(len) {
                continue;
            }
            if let Some(hit) = self.prefixes.get(&token[..len]) {
                return Some(hit);
            }
        }
        None
    }

    pub fn lookup(&self, callsign: &str) -> Option<DxccEntry> {
        let mut clean = callsign.trim().to_ascii_uppercase();
        if clean.starts_with('<') && clean.ends_with('>') && clean.len() >= 2 {
            clean = clean[1..clean.len() - 1].to_owned();
        }
        if clean.is_empty() || clean == "..." {
            return None;
        }

        if let Some(exact) = self.exact_calls.get(&clean) {
            return Some(exact.clone());
        }

        if !clean.contains('/') {
            return self.match_simple(&clean).cloned();
        }

        let parts: Vec<&str> = clean.split('/').filter(|p| !p.is_empty()).collect();
        if parts.is_empty() {
            return None;
        }

        if parts[1..].contains(&"MM") {
            return Some(DxccEntry {
                country: "Maritime Mobile".to_owned(),
                country_zh: "海上移动".to_owned(),
                continent: String::new(),
                cq_zone: 0,
                itu_zone: 0,
            });
        }

        let mut geo_parts = vec![parts[0]];
        for &suffix in &parts[1..] {
            if is_non_geo_suffix(suffix) {
                continue;
            }
            geo_parts.push(suffix);
        }

        if geo_parts.len() == 1 {
            return self.match_simple(geo_parts[0]).cloned();
        }

        // Single-digit call-area suffix such as W1AW/4 -> W4AW.
        if geo_parts.len() == 2
            && geo_parts[1].len() == 1
            && geo_parts[1].bytes().all(|b| b.is_ascii_digit())
        {
            let digit = geo_parts[1].as_bytes()[0] as char;
            let swapped = replace_first_digit(geo_parts[0], digit);
            if let Some(hit) = self.match_simple(&swapped) {
                return Some(hit.clone());
            }
            return self.match_simple(geo_parts[0]).cloned();
        }

        // Geographic prefix/area indicator (e.g. DU1/NF0O, W1AW/KH6, 3A/4Z5KJ):
        // try shorter parts first, then longer parts.
        geo_parts.sort_by_key(|p| p.len());
        for cand in geo_parts {
            if let Some(hit) = self.match_simple(cand) {
                return Some(hit.clone());
            }
        }
        None
    }

    /// Extract sender callsign from a decoded FT8 message and resolve its DXCC entity.
    pub fn lookup_message(&self, msg: &str) -> Option<DxccEntry> {
        let (call, _) = extract_ft8_spot(msg)?;
        self.lookup(&call)
    }
}

fn flush_aliases(
    base: &DxccEntry,
    raw_block: &str,
    prefixes: &mut HashMap<String, DxccEntry>,
    exact_calls: &mut HashMap<String, DxccEntry>,
) {
    for raw_tok in raw_block.split(',') {
        let mut tok = raw_tok.trim().trim_end_matches(';').trim();
        if tok.is_empty() {
            continue;
        }
        let is_exact = tok.starts_with('=');
        if is_exact {
            tok = &tok[1..];
        }

        let (clean, cq_ov, itu_ov, cont_ov) = parse_alias_token(tok);
        if clean.is_empty() {
            continue;
        }

        let eff = if cq_ov.is_some() || itu_ov.is_some() || cont_ov.is_some() {
            DxccEntry {
                country: base.country.clone(),
                country_zh: base.country_zh.clone(),
                continent: cont_ov.unwrap_or_else(|| base.continent.clone()),
                cq_zone: cq_ov.unwrap_or(base.cq_zone),
                itu_zone: itu_ov.unwrap_or(base.itu_zone),
            }
        } else {
            base.clone()
        };

        if is_exact {
            exact_calls.insert(clean, eff);
        } else {
            prefixes.insert(clean, eff);
        }
    }
}

/// Strip `(...)`, `[...]`, `<...>`, `{...}`, `~...~` annotations from a cty.dat
/// alias token while extracting optional CQ/ITU/continent overrides.
fn parse_alias_token(tok: &str) -> (String, Option<u8>, Option<u8>, Option<String>) {
    let bytes = tok.as_bytes();
    let mut clean = String::with_capacity(tok.len());
    let mut cq_ov = None;
    let mut itu_ov = None;
    let mut cont_ov = None;
    let mut i = 0;

    while i < bytes.len() {
        let close = match bytes[i] {
            b'(' => Some(b')'),
            b'[' => Some(b']'),
            b'<' => Some(b'>'),
            b'{' => Some(b'}'),
            b'~' => Some(b'~'),
            _ => None,
        };
        if let Some(delim) = close {
            let start = i + 1;
            let mut end = start;
            while end < bytes.len() && bytes[end] != delim {
                end += 1;
            }
            if end < bytes.len() {
                let inner = &tok[start..end];
                match bytes[i] {
                    b'(' => {
                        if let Ok(v) = inner.parse::<u8>() {
                            cq_ov = Some(v);
                        }
                    }
                    b'[' => {
                        if let Ok(v) = inner.parse::<u8>() {
                            itu_ov = Some(v);
                        }
                    }
                    b'{' => {
                        if inner.len() == 2 && inner.bytes().all(|b| b.is_ascii_alphabetic()) {
                            cont_ov = Some(inner.to_ascii_uppercase());
                        }
                    }
                    _ => {}
                }
                i = end + 1;
                continue;
            }
        }
        let ch = tok[i..].chars().next().unwrap();
        if !ch.is_whitespace() {
            clean.push(ch.to_ascii_uppercase());
        }
        i += ch.len_utf8();
    }

    (clean, cq_ov, itu_ov, cont_ov)
}

fn replace_first_digit(s: &str, digit: char) -> String {
    let mut out = String::with_capacity(s.len());
    let mut replaced = false;
    for ch in s.chars() {
        if !replaced && ch.is_ascii_digit() {
            out.push(digit);
            replaced = true;
        } else {
            out.push(ch);
        }
    }
    out
}

fn is_non_geo_suffix(s: &str) -> bool {
    matches!(
        s,
        "P" | "M"
            | "QRP"
            | "LH"
            | "B"
            | "R"
            | "A"
            | "T"
            | "AM"
            | "AG"
            | "AE"
            | "KT"
            | "YL"
            | "BCN"
            | "J"
            | "N"
    )
}

/// Validate a 4- or 6-character Maidenhead grid locator (rejecting `RR73`).
pub fn is_valid_grid(token: &str) -> bool {
    let t = token.trim();
    if t.eq_ignore_ascii_case("RR73") {
        return false;
    }
    let b = t.as_bytes();
    let valid4 = b.len() >= 4
        && (b'A'..=b'R').contains(&b[0].to_ascii_uppercase())
        && (b'A'..=b'R').contains(&b[1].to_ascii_uppercase())
        && b[2].is_ascii_digit()
        && b[3].is_ascii_digit();
    if !valid4 {
        return false;
    }
    match b.len() {
        4 => true,
        6 => {
            (b'A'..=b'X').contains(&b[4].to_ascii_uppercase())
                && (b'A'..=b'X').contains(&b[5].to_ascii_uppercase())
        }
        _ => false,
    }
}

fn is_callsign_core(part: &str) -> bool {
    // Equivalent to `^[A-Z0-9]{1,3}[0-9][A-Z]{1,6}$`.
    let b = part.as_bytes();
    if !(3..=10).contains(&b.len()) {
        return false;
    }
    let mut suffix_alpha = 0usize;
    for &ch in b.iter().rev() {
        if ch.is_ascii_uppercase() {
            suffix_alpha += 1;
        } else {
            break;
        }
    }
    if !(1..=6).contains(&suffix_alpha) {
        return false;
    }
    let digit_pos = match b.len().checked_sub(suffix_alpha + 1) {
        Some(pos) => pos,
        None => return false,
    };
    if !(1..=3).contains(&digit_pos) {
        return false;
    }
    b[digit_pos].is_ascii_digit() && b[..digit_pos].iter().all(|c| c.is_ascii_alphanumeric())
}

/// Validate an amateur radio callsign token (stripping optional `<...>` hash brackets).
pub fn is_valid_callsign(token: &str) -> bool {
    let clean = clean_callsign(token);
    if clean.is_empty() || clean == "..." {
        return false;
    }
    if matches!(
        clean.as_str(),
        "CQ" | "DE" | "QRZ" | "RR73" | "RRR" | "73" | "R" | "TNX" | "PSE" | "TEST"
    ) {
        return false;
    }
    if !(3..=15).contains(&clean.len()) {
        return false;
    }
    let parts: Vec<&str> = clean.split('/').collect();
    if parts.len() > 3 || parts.iter().any(|p| p.is_empty() || !p.bytes().all(|b| b.is_ascii_alphanumeric())) {
        return false;
    }
    parts.iter().any(|part| is_callsign_core(part))
}

fn clean_callsign(token: &str) -> String {
    let t = token.trim().to_ascii_uppercase();
    if t.starts_with('<') && t.ends_with('>') && t.len() >= 2 {
        t[1..t.len() - 1].to_owned()
    } else {
        t
    }
}

/// Extract `(sender_callsign, sender_locator)` from a decoded FT8 message.
pub fn extract_ft8_spot(msg: &str) -> Option<(String, String)> {
    let tokens: Vec<String> = msg
        .split_whitespace()
        .map(|s| s.to_ascii_uppercase())
        .collect();
    if tokens.len() < 2 {
        return None;
    }

    let (sender_tok, grid_tok): (&str, &str) = if tokens[0] == "CQ" {
        if tokens.len() >= 3
            && tokens[1].len() <= 4
            && tokens[1].bytes().all(|b| b.is_ascii_alphanumeric())
            && !is_valid_grid(&tokens[2])
            && is_valid_callsign(&tokens[2])
        {
            (
                tokens[2].as_str(),
                tokens.get(3).map(String::as_str).unwrap_or(""),
            )
        } else {
            (
                tokens[1].as_str(),
                tokens.get(2).map(String::as_str).unwrap_or(""),
            )
        }
    } else if tokens[0] == "DE" {
        (
            tokens[1].as_str(),
            tokens.get(2).map(String::as_str).unwrap_or(""),
        )
    } else if tokens[0] == "TU;" && tokens.len() >= 3 {
        (
            tokens[2].as_str(),
            tokens.get(3).map(String::as_str).unwrap_or(""),
        )
    } else if tokens.get(1).map(String::as_str) == Some("RR73;") && tokens.len() >= 4 {
        (
            tokens[3].as_str(),
            tokens.get(4).map(String::as_str).unwrap_or(""),
        )
    } else {
        let cand = match tokens.get(2).map(String::as_str) {
            Some("R") => tokens.get(3).map(String::as_str).unwrap_or(""),
            Some(v) => v,
            None => "",
        };
        (tokens[1].as_str(), cand)
    };

    if sender_tok.contains("<...>") || sender_tok == "..." {
        return None;
    }
    if !is_valid_callsign(sender_tok) {
        return None;
    }

    let sender_call = clean_callsign(sender_tok);
    let sender_grid = if is_valid_grid(grid_tok) {
        grid_tok.to_ascii_uppercase()
    } else {
        String::new()
    };
    Some((sender_call, sender_grid))
}

fn entity_zh(name: &str) -> &str {
    match name {
        "China" => "中国",
        "Taiwan" => "中国台湾",
        "Hong Kong" => "中国香港",
        "Macao" => "中国澳门",
        "Pratas Island" => "中国东沙群岛",
        "Scarborough Reef" => "中国黄岩岛",
        "Spratly Islands" => "南沙群岛",
        "Japan" => "日本",
        "Minami Torishima" => "南鸟岛",
        "Ogasawara" => "小笠原群岛",
        "Republic of Korea" => "韩国",
        "DPR of Korea" => "朝鲜",
        "Asiatic Russia" => "俄罗斯(亚)",
        "European Russia" => "俄罗斯(欧)",
        "Kaliningrad" => "加里宁格勒",
        "Franz Josef Land" => "法兰士约瑟夫地",
        "Philippines" => "菲律宾",
        "Indonesia" => "印度尼西亚",
        "Thailand" => "泰国",
        "Vietnam" => "越南",
        "West Malaysia" => "马来西亚(西)",
        "East Malaysia" => "马来西亚(东)",
        "Singapore" => "新加坡",
        "Brunei Darussalam" => "文莱",
        "Cambodia" => "柬埔寨",
        "Laos" => "老挝",
        "Myanmar" => "缅甸",
        "India" => "印度",
        "Andaman & Nicobar Is." => "安达曼群岛",
        "Lakshadweep Islands" => "拉克沙群岛",
        "Sri Lanka" => "斯里兰卡",
        "Nepal" => "尼泊尔",
        "Bangladesh" => "孟加拉国",
        "Pakistan" => "巴基斯坦",
        "Mongolia" => "蒙古",
        "Kazakhstan" => "哈萨克斯坦",
        "Kyrgyzstan" => "吉尔吉斯斯坦",
        "Uzbekistan" => "乌兹别克斯坦",
        "Tajikistan" => "塔吉克斯坦",
        "Turkmenistan" => "土库曼斯坦",
        "United Arab Emirates" => "阿联酋",
        "Saudi Arabia" => "沙特阿拉伯",
        "Qatar" => "卡塔尔",
        "Kuwait" => "科威特",
        "Oman" => "阿曼",
        "Bahrain" => "巴林",
        "Israel" => "以色列",
        "Jordan" => "约旦",
        "Turkey" => "土耳其",
        "Asiatic Turkey" => "土耳其(亚)",
        "European Turkey" => "土耳其(欧)",
        "Cyprus" => "塞浦路斯",
        "Australia" => "澳大利亚",
        "Lord Howe Island" => "豪勋爵岛",
        "Norfolk Island" => "诺福克岛",
        "Christmas Island" => "圣诞岛",
        "Cocos (Keeling) Is." => "科科斯群岛",
        "New Zealand" => "新西兰",
        "Chatham Islands" => "查塔姆群岛",
        "Fiji" => "斐济",
        "New Caledonia" => "新喀里多尼亚",
        "Papua New Guinea" => "巴布亚新几内亚",
        "Guam" => "关岛",
        "Mariana Islands" => "马里亚纳群岛",
        "Hawaii" => "夏威夷",
        "Alaska" => "阿拉斯加",
        "United States" => "美国",
        "Canada" => "加拿大",
        "Mexico" => "墨西哥",
        "Brazil" => "巴西",
        "Argentina" => "阿根廷",
        "Chile" => "智利",
        "Colombia" => "哥伦比亚",
        "Peru" => "秘鲁",
        "Uruguay" => "乌拉圭",
        "Venezuela" => "委内瑞拉",
        "Ecuador" => "厄瓜多尔",
        "Puerto Rico" => "波多黎各",
        "Cuba" => "古巴",
        "Dominican Republic" => "多米尼加",
        "England" => "英国(英格兰)",
        "Scotland" => "英国(苏格兰)",
        "Wales" => "英国(威尔士)",
        "Northern Ireland" => "英国(北爱尔兰)",
        "Isle of Man" => "马恩岛",
        "Jersey" => "泽西岛",
        "Guernsey" => "根西岛",
        "Ireland" => "爱尔兰",
        "France" => "法国",
        "Germany" | "Fed. Rep. of Germany" => "德国",
        "Italy" => "意大利",
        "Sardinia" => "撒丁岛",
        "Spain" => "西班牙",
        "Balearic Islands" => "巴利阿里群岛",
        "Canary Islands" => "加那利群岛",
        "Portugal" => "葡萄牙",
        "Madeira Islands" => "马德拉群岛",
        "Azores" => "亚速尔群岛",
        "Netherlands" => "荷兰",
        "Belgium" => "比利时",
        "Switzerland" => "瑞士",
        "Austria" => "奥地利",
        "Poland" => "波兰",
        "Czech Republic" => "捷克",
        "Slovak Republic" => "斯洛伐克",
        "Hungary" => "匈牙利",
        "Romania" => "罗马尼亚",
        "Bulgaria" => "保加利亚",
        "Greece" => "希腊",
        "Crete" => "克里特岛",
        "Sweden" => "瑞典",
        "Norway" => "挪威",
        "Finland" => "芬兰",
        "Denmark" => "丹麦",
        "Iceland" => "冰岛",
        "Ukraine" => "乌克兰",
        "Belarus" => "白俄罗斯",
        "Lithuania" => "立陶宛",
        "Latvia" => "拉脱维亚",
        "Estonia" => "爱沙尼亚",
        "Croatia" => "克罗地亚",
        "Serbia" => "塞尔维亚",
        "Slovenia" => "斯洛文尼亚",
        "South Africa" => "南非",
        "Egypt" => "埃及",
        "Morocco" => "摩洛哥",
        "Kenya" => "肯尼亚",
        "Mauritius" => "毛里求斯",
        "Reunion Island" => "留尼汪岛",
        "French Polynesia" => "法属波利尼西亚",
        "Samoa" => "萨摩亚",
        "American Samoa" => "美属萨摩亚",
        "Tonga" => "汤加",
        "Palau" => "帕劳",
        "Micronesia" => "密克罗尼西亚",
        "Marshall Islands" => "马绍尔群岛",
        "Antarctica" => "南极洲",
        _ => name,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_cty_resolves_common_and_portable_callsigns() {
        let db = DxccLookup::global();
        assert!(db.entity_count() > 300);

        let cn = db.lookup("BY5HB").expect("BY5HB");
        assert_eq!(cn.country, "China");
        assert_eq!(cn.country_zh, "中国");

        let jp = db.lookup("JA1FWS").expect("JA1FWS");
        assert_eq!(jp.country, "Japan");
        assert_eq!(jp.country_zh, "日本");

        let tw = db.lookup("BV2LA").expect("BV2LA");
        assert_eq!(tw.country, "Taiwan");
        assert_eq!(tw.country_zh, "中国台湾");

        let hk = db.lookup("VR2XMT").expect("VR2XMT");
        assert_eq!(hk.country, "Hong Kong");
        assert_eq!(hk.country_zh, "中国香港");

        let us = db.lookup("W1AW/4").expect("W1AW/4");
        assert_eq!(us.country, "United States");
        assert_eq!(us.country_zh, "美国");

        let hi = db.lookup("W1AW/KH6").expect("W1AW/KH6");
        assert_eq!(hi.country, "Hawaii");
        assert_eq!(hi.country_zh, "夏威夷");

        let ph = db.lookup("DU1/NF0O").expect("DU1/NF0O");
        assert_eq!(ph.country, "Philippines");
        assert_eq!(ph.country_zh, "菲律宾");

        let mm = db.lookup("K1ABC/MM").expect("K1ABC/MM");
        assert_eq!(mm.country, "Maritime Mobile");
        assert_eq!(mm.country_zh, "海上移动");
    }

    #[test]
    fn spot_extraction_handles_cq_qso_hash_and_compound_messages() {
        assert_eq!(
            extract_ft8_spot("CQ BY5HB OL78"),
            Some(("BY5HB".to_owned(), "OL78".to_owned()))
        );
        assert_eq!(
            extract_ft8_spot("CQ DX JA1FWS QM05"),
            Some(("JA1FWS".to_owned(), "QM05".to_owned()))
        );
        assert_eq!(
            extract_ft8_spot("BG5ATV <E51A> RR73"),
            Some(("E51A".to_owned(), String::new()))
        );
        assert_eq!(
            extract_ft8_spot("BG5ATV VK3AMP R PM00"),
            Some(("VK3AMP".to_owned(), "PM00".to_owned()))
        );
        assert_eq!(extract_ft8_spot("K1ABC <...> -10"), None);
        assert!(!is_valid_grid("RR73"));
        assert!(is_valid_grid("OL78"));
        assert!(is_valid_grid("PM00aa"));
    }
}

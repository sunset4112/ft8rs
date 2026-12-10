#!/usr/bin/env python3
"""CTY.DAT DXCC country/entity lookup for ft8.rs Web UI."""

from __future__ import annotations

from dataclasses import dataclass
from pathlib import Path
import re
from typing import Any

_DEFAULT_CTY_PATHS = (
    Path(__file__).resolve().parent / "cty.dat",
    Path("/usr/share/hamradio-files/cty.dat"),
    Path("/usr/share/wsjtx/cty.dat"),
    Path("/usr/share/jtdx/cty.dat"),
)

_NON_GEO_SUFFIXES = {
    "P",
    "M",
    "QRP",
    "LH",
    "B",
    "R",
    "A",
    "T",
    "AM",
    "AG",
    "AE",
    "KT",
    "YL",
    "BCN",
    "J",
    "N",
}

_OVERRIDE_CQ_RE = re.compile(r"\((\d+)\)")
_OVERRIDE_ITU_RE = re.compile(r"\[(\d+)\]")
_OVERRIDE_CONT_RE = re.compile(r"\{([A-Z]{2})\}")
_STRIP_ANNOT_RE = re.compile(r"\([^)]*\)|\[[^\]]*\]|<[^>]*>|\{[^}]*\}|~[^~]*~")

ENTITY_ZH: dict[str, str] = {
    "China": "中国",
    "Taiwan": "中国台湾",
    "Hong Kong": "中国香港",
    "Macao": "中国澳门",
    "Pratas Island": "中国东沙群岛",
    "Scarborough Reef": "中国黄岩岛",
    "Spratly Islands": "南沙群岛",
    "Japan": "日本",
    "Minami Torishima": "南鸟岛",
    "Ogasawara": "小笠原群岛",
    "Republic of Korea": "韩国",
    "DPR of Korea": "朝鲜",
    "Asiatic Russia": "俄罗斯(亚)",
    "European Russia": "俄罗斯(欧)",
    "Kaliningrad": "加里宁格勒",
    "Franz Josef Land": "法兰士约瑟夫地",
    "Philippines": "菲律宾",
    "Indonesia": "印度尼西亚",
    "Thailand": "泰国",
    "Vietnam": "越南",
    "West Malaysia": "马来西亚(西)",
    "East Malaysia": "马来西亚(东)",
    "Singapore": "新加坡",
    "Brunei Darussalam": "文莱",
    "Cambodia": "柬埔寨",
    "Laos": "老挝",
    "Myanmar": "缅甸",
    "India": "印度",
    "Andaman & Nicobar Is.": "安达曼群岛",
    "Lakshadweep Islands": "拉克沙群岛",
    "Sri Lanka": "斯里兰卡",
    "Nepal": "尼泊尔",
    "Bangladesh": "孟加拉国",
    "Pakistan": "巴基斯坦",
    "Mongolia": "蒙古",
    "Kazakhstan": "哈萨克斯坦",
    "Kyrgyzstan": "吉尔吉斯斯坦",
    "Uzbekistan": "乌兹别克斯坦",
    "Tajikistan": "塔吉克斯坦",
    "Turkmenistan": "土库曼斯坦",
    "United Arab Emirates": "阿联酋",
    "Saudi Arabia": "沙特阿拉伯",
    "Qatar": "卡塔尔",
    "Kuwait": "科威特",
    "Oman": "阿曼",
    "Bahrain": "巴林",
    "Israel": "以色列",
    "Jordan": "约旦",
    "Turkey": "土耳其",
    "Asiatic Turkey": "土耳其(亚)",
    "European Turkey": "土耳其(欧)",
    "Cyprus": "塞浦路斯",
    "Australia": "澳大利亚",
    "Lord Howe Island": "豪勋爵岛",
    "Norfolk Island": "诺福克岛",
    "Christmas Island": "圣诞岛",
    "Cocos (Keeling) Is.": "科科斯群岛",
    "New Zealand": "新西兰",
    "Chatham Islands": "查塔姆群岛",
    "Fiji": "斐济",
    "New Caledonia": "新喀里多尼亚",
    "Papua New Guinea": "巴布亚新几内亚",
    "Guam": "关岛",
    "Mariana Islands": "马里亚纳群岛",
    "Hawaii": "夏威夷",
    "Alaska": "阿拉斯加",
    "United States": "美国",
    "Canada": "加拿大",
    "Mexico": "墨西哥",
    "Brazil": "巴西",
    "Argentina": "阿根廷",
    "Chile": "智利",
    "Colombia": "哥伦比亚",
    "Peru": "秘鲁",
    "Uruguay": "乌拉圭",
    "Venezuela": "委内瑞拉",
    "Ecuador": "厄瓜多尔",
    "Puerto Rico": "波多黎各",
    "Cuba": "古巴",
    "Dominican Republic": "多米尼加",
    "England": "英国(英格兰)",
    "Scotland": "英国(苏格兰)",
    "Wales": "英国(威尔士)",
    "Northern Ireland": "英国(北爱尔兰)",
    "Isle of Man": "马恩岛",
    "Jersey": "泽西岛",
    "Guernsey": "根西岛",
    "Ireland": "爱尔兰",
    "France": "法国",
    "Germany": "德国",
    "Fed. Rep. of Germany": "德国",
    "Italy": "意大利",
    "Sardinia": "撒丁岛",
    "Spain": "西班牙",
    "Balearic Islands": "巴利阿里群岛",
    "Canary Islands": "加那利群岛",
    "Portugal": "葡萄牙",
    "Madeira Islands": "马德拉群岛",
    "Azores": "亚速尔群岛",
    "Netherlands": "荷兰",
    "Belgium": "比利时",
    "Switzerland": "瑞士",
    "Austria": "奥地利",
    "Poland": "波兰",
    "Czech Republic": "捷克",
    "Slovak Republic": "斯洛伐克",
    "Hungary": "匈牙利",
    "Romania": "罗马尼亚",
    "Bulgaria": "保加利亚",
    "Greece": "希腊",
    "Crete": "克里特岛",
    "Sweden": "瑞典",
    "Norway": "挪威",
    "Finland": "芬兰",
    "Denmark": "丹麦",
    "Iceland": "冰岛",
    "Ukraine": "乌克兰",
    "Belarus": "白俄罗斯",
    "Lithuania": "立陶宛",
    "Latvia": "拉脱维亚",
    "Estonia": "爱沙尼亚",
    "Croatia": "克罗地亚",
    "Serbia": "塞尔维亚",
    "Slovenia": "斯洛文尼亚",
    "South Africa": "南非",
    "Egypt": "埃及",
    "Morocco": "摩洛哥",
    "Kenya": "肯尼亚",
    "Mauritius": "毛里求斯",
    "Reunion Island": "留尼汪岛",
    "French Polynesia": "法属波利尼西亚",
    "Samoa": "萨摩亚",
    "American Samoa": "美属萨摩亚",
    "Tonga": "汤加",
    "Palau": "帕劳",
    "Micronesia": "密克罗尼西亚",
    "Marshall Islands": "马绍尔群岛",
    "Antarctica": "南极洲",
}


@dataclass(frozen=True)
class DxccEntry:
    country: str
    country_zh: str
    continent: str
    cq_zone: int
    itu_zone: int

    def to_dict(self) -> dict[str, Any]:
        return {
            "country": self.country,
            "country_zh": self.country_zh,
            "continent": self.continent,
            "cq_zone": self.cq_zone,
            "itu_zone": self.itu_zone,
        }


class DxccLookup:
    """In-memory longest-prefix & exact-call DXCC lookup backed by cty.dat."""

    def __init__(self, cty_path: Path | None = None) -> None:
        self.prefixes: dict[str, DxccEntry] = {}
        self.exact_calls: dict[str, DxccEntry] = {}
        self.entity_count = 0
        self.loaded_path: str = ""

        target = self._resolve_path(cty_path)
        if target is not None:
            self._load_cty(target)

    @staticmethod
    def _resolve_path(explicit: Path | None) -> Path | None:
        if explicit is not None:
            return explicit if explicit.is_file() else None
        for cand in _DEFAULT_CTY_PATHS:
            if cand.is_file():
                return cand
        return None

    def _load_cty(self, path: Path) -> None:
        base_entry: DxccEntry | None = None
        alias_buf: list[str] = []

        def flush_aliases(entry: DxccEntry, raw_block: str) -> None:
            for raw_tok in raw_block.split(","):
                tok = raw_tok.strip().rstrip(";").strip()
                if not tok:
                    continue
                is_exact = tok.startswith("=")
                if is_exact:
                    tok = tok[1:]

                cq_m = _OVERRIDE_CQ_RE.search(tok)
                itu_m = _OVERRIDE_ITU_RE.search(tok)
                cont_m = _OVERRIDE_CONT_RE.search(tok)

                clean = _STRIP_ANNOT_RE.sub("", tok).strip().upper()
                if not clean:
                    continue

                if cq_m or itu_m or cont_m:
                    eff = DxccEntry(
                        country=entry.country,
                        country_zh=entry.country_zh,
                        continent=cont_m.group(1) if cont_m else entry.continent,
                        cq_zone=int(cq_m.group(1)) if cq_m else entry.cq_zone,
                        itu_zone=int(itu_m.group(1)) if itu_m else entry.itu_zone,
                    )
                else:
                    eff = entry

                if is_exact:
                    self.exact_calls[clean] = eff
                else:
                    self.prefixes[clean] = eff

        with path.open("r", encoding="utf-8", errors="replace") as fh:
            for raw_line in fh:
                line = raw_line.rstrip("\r\n")
                if not line.strip():
                    continue
                if not raw_line[0].isspace() and ":" in line:
                    parts = [p.strip() for p in line.split(":")]
                    if len(parts) >= 8:
                        name = parts[0]
                        cq = int(parts[1]) if parts[1].isdigit() else 0
                        itu = int(parts[2]) if parts[2].isdigit() else 0
                        cont = parts[3].upper()
                        primary = parts[7].lstrip("*").strip().upper()
                        zh = ENTITY_ZH.get(name, name)
                        base_entry = DxccEntry(
                            country=name,
                            country_zh=zh,
                            continent=cont,
                            cq_zone=cq,
                            itu_zone=itu,
                        )
                        self.entity_count += 1
                        if primary and primary not in self.prefixes:
                            self.prefixes[primary] = base_entry
                        alias_buf.clear()
                        continue

                if base_entry is not None:
                    alias_buf.append(line)
                    if ";" in line:
                        flush_aliases(base_entry, "".join(alias_buf))
                        alias_buf.clear()
                        base_entry = None

        self.loaded_path = str(path)

    def _match_simple(self, token: str) -> DxccEntry | None:
        if not token:
            return None
        exact = self.exact_calls.get(token)
        if exact is not None:
            return exact
        for length in range(len(token), 0, -1):
            hit = self.prefixes.get(token[:length])
            if hit is not None:
                return hit
        return None

    def lookup(self, callsign: str) -> dict[str, Any] | None:
        clean = callsign.strip().upper()
        if clean.startswith("<") and clean.endswith(">"):
            clean = clean[1:-1]
        if not clean or clean == "...":
            return None

        exact = self.exact_calls.get(clean)
        if exact is not None:
            return exact.to_dict()

        if "/" not in clean:
            hit = self._match_simple(clean)
            return hit.to_dict() if hit is not None else None

        parts = [p for p in clean.split("/") if p]
        if not parts:
            return None

        if "MM" in parts[1:]:
            return {
                "country": "Maritime Mobile",
                "country_zh": "海上移动",
                "continent": "",
                "cq_zone": 0,
                "itu_zone": 0,
            }

        geo_parts = [parts[0]]
        for suffix in parts[1:]:
            if suffix in _NON_GEO_SUFFIXES:
                continue
            geo_parts.append(suffix)

        if len(geo_parts) == 1:
            hit = self._match_simple(geo_parts[0])
            return hit.to_dict() if hit is not None else None

        # Handle single-digit call-area suffix such as W1AW/4 -> W4AW
        if len(geo_parts) == 2 and len(geo_parts[1]) == 1 and geo_parts[1].isdigit():
            swapped = re.sub(r"\d", geo_parts[1], geo_parts[0], count=1)
            hit = self._match_simple(swapped) or self._match_simple(geo_parts[0])
            return hit.to_dict() if hit is not None else None

        # Geographic prefix/area indicator (e.g. DU1/NF0O, W1AW/KH6, 3A/4Z5KJ):
        # try shorter parts first, then longer parts.
        for cand in sorted(geo_parts, key=len):
            hit = self._match_simple(cand)
            if hit is not None:
                return hit.to_dict()
        return None


//! Presentation-only language preference. Protocol messages and decode rows stay unchanged.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Language {
    #[default]
    Auto,
    English,
    Chinese,
}

impl Language {
    pub const ALL: [Self; 3] = [Self::Auto, Self::English, Self::Chinese];

    pub fn parse(value: &str) -> Self {
        match value {
            "en" => Self::English,
            "zh" => Self::Chinese,
            _ => Self::Auto,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::English => "en",
            Self::Chinese => "zh",
        }
    }

    pub fn label(self, locale: Locale) -> &'static str {
        match self {
            Self::Auto => locale.text("Automatic (System)"),
            Self::English => "English",
            Self::Chinese => "中文",
        }
    }

    pub fn resolve_system(self) -> Locale {
        if self == Self::Auto {
            self.resolve(sys_locale::get_locale().as_deref())
        } else {
            self.resolve(None)
        }
    }

    fn resolve(self, system_locale: Option<&str>) -> Locale {
        match self {
            Self::English => Locale::English,
            Self::Chinese => Locale::Chinese,
            Self::Auto => {
                let language = system_locale
                    .unwrap_or("")
                    .split(['-', '_', '.', '@'])
                    .next()
                    .unwrap_or("");
                if language.eq_ignore_ascii_case("zh") {
                    Locale::Chinese
                } else {
                    Locale::English
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Locale {
    English,
    Chinese,
}

impl Locale {
    /// Unknown text (e.g. an operating-system error) remains available verbatim.
    pub fn text(self, english: &str) -> &str {
        if self == Self::English {
            return english;
        }
        match english {
            "About" => "关于",
            "About ft8.rs" => "关于 ft8.rs",
            "Settings" => "设置",
            "Settings…" => "设置…",
            "Profile" => "解码方案",
            "Display" => "显示",
            "Language" => "语言",
            "Developer Mode" => "开发者模式",
            "Collect Debug Information" => "搜集调试信息",
            "Save Debug Information" => "保存调试信息",
            "Open Debug Information Folder" => "打开调试信息目录",
            "Debug information saved" => "调试信息已保存",
            "Unable to save debug information" => "无法保存调试信息",
            "Unable to open debug information folder" => "无法打开调试信息目录",
            "Quit" => "退出",
            "Automatic (System)" => "自动（跟随系统）",
            "General" => "通用",
            "My Station" => "本站信息",
            "Calibrate system time" => "校准系统时间",
            "Calibrate now" => "立即校准",
            "Calibrating…" => "校准中…",
            "Verification unavailable" => "复测未收到有效响应",
            "Remaining offset" => "复测偏差",
            "System time calibrated" => "系统时间已校准",
            "System time is within tolerance" => "系统时间已在允许范围内",
            "Measured offset" => "测得偏差",
            "No valid NTP response" => "校准失败，未收到有效 NTP 响应",
            "Time calibration cancelled" => "已取消时间校准",
            "Unable to set system time" => "无法设置系统时间",
            "Audio" => "音频",
            "Decode" => "解码",
            "Frequency" => "频率",
            "Output" => "输出",
            "Compare" => "对比",
            "Advanced" => "高级",
            "Callsign" => "呼号",
            "Grid" => "网格",
            "RX" => "接收频率",
            "Drag to adjust the receive frequency, or click to type." => "拖动调整接收频率，或点击输入。",
            "Stop monitoring" => "停止监听",
            "Start monitoring" => "开始监听",
            "Input device" => "输入设备",
            "Default" => "系统默认",
            "Channel" => "声道",
            "Mono" => "单声道",
            "Left" => "左声道",
            "Right" => "右声道",
            "Mix (average)" => "混合（取平均）",
            "Input level" => "输入电平",
            " (near clipping)" => "（接近削波）",
            "silent (−inf dBFS)" => "静音（−inf dBFS）",
            "— (start monitoring)" => "—（请开始监听）",
            "Mono requests one channel; if unavailable, uses channel 1." => "单声道优先请求一个声道；不可用时使用声道 1。",
            "Mix averages all channels and can cancel opposite-phase audio." => "混合模式取所有声道的平均值，反相信号可能互相抵消。",
            "Controls both JTDX paths in Hybrid." => "控制 Hybrid 中的两条 JTDX 路径。",
            "Exp. decoder" => "实验解码器",
            "Adds weak stable-signal and interference recovery. Results carry exp; processing may take about 10 seconds." => "增加稳定弱信号及干扰恢复。结果以 exp 标记；处理可能需要约 10 秒。",
            "Low (Hz)" => "下限（Hz）",
            "High (Hz)" => "上限（Hz）",
            "UDP reports" => "UDP 上报",
            "Host" => "主机",
            "Port" => "端口",
            "Listen to UDP" => "监听 UDP",
            "Match ± Hz" => "匹配容差（± Hz）",
            "Merges WSJT-X decodes with the local ones to compare sensitivity." => "合并 WSJT-X 与本地解码结果以对比灵敏度。",
            "Color shows the source:" => "颜色表示来源：",
            "only WSJT-X" => "仅 WSJT-X",
            "only ft8.rs" => "仅 ft8.rs",
            "both decoders" => "两者均解出",
            "Hide <...> calls" => "隐藏 <...> 呼号",
            "Hide contest messages" => "隐藏竞赛消息",
            "Hide telemetry" => "隐藏遥测",
            "Decoder changes take effect at the next slot." => "解码设置将在下一个时隙生效。",
            "DX information" => "DX 信息",
            "No data yet" => "暂无数据",
            "Target" => "目标",
            "Focus frequencies (Hz)" => "重点频率（Hz）",
            "Target TX slot" => "对方发射时隙",
            "Even" => "偶数",
            "Odd" => "奇数",
            " (user)" => "（手动设置）",
            " (decoded)" => "（解码获得）",
            "Switch DX target" => "切换 DX 目标",
            "This clears the collected DX information." => "这会清除已收集的 DX 信息。",
            "Audio monitoring stopped" => "音频监听已停止",
            "Audio input was interrupted. Check the receiver or audio device, then start monitoring again." => {
                "音频输入已中断。请检查接收机或音频设备，恢复后可重新开始监听。"
            }
            "OK" => "确定",
            "Cancel" => "取消",
            "Switch" => "切换",
            "Audio discontinuity reports" => "音频不连续报告",
            "monitoring continues" => "监听继续",
            "Frequency range must contain numbers" => "频率范围必须为数字",
            "Frequency range must satisfy 0 ≤ Low < High ≤ 5000 Hz" => "频率范围必须满足 0 ≤ 下限 < 上限 ≤ 5000 Hz",
            "RX frequency must be a number" => "接收频率必须为数字",
            "RX frequency must be finite and between 0 and 5000 Hz" => "接收频率必须为 0 至 5000 Hz 之间的有限数值",
            "UDP port must be an integer from 1 to 65535" => "UDP 端口必须为 1 至 65535 的整数",
            "UDP report host is required" => "请填写 UDP 上报主机",
            "UDP listen host is required" => "请填写 UDP 监听主机",
            "DX requires a target callsign." => "DX 解码方案需要目标呼号。",
            "Country" => "国家",
            "Show country (DXCC)" => "显示国家/地区 (DXCC)",
            "Audio source" => "音频来源",
            "Soundcard" => "本机声卡 / 虚拟音频",
            "FlexRadio Network (DAX)" => "FlexRadio 网络直连 (DAX)",
            "FlexRadio" => "FlexRadio 网络直连",
            "Connection mode" => "连接模式",
            "MultiFLEX (follow SmartSDR)" => "MultiFLEX（跟随 SmartSDR）",
            "Standalone (headless slice)" => "独立模式（无 SmartSDR 自动建 Slice）",
            "Radio host" => "电台 IP 地址",
            "Leave empty for LAN auto-discovery" => "留空自动扫描局域网电台",
            "DAX channel" => "DAX 通道",
            "Station (optional)" => "站点名（可选）",
            "Initial freq (MHz)" => "初始频率 (MHz)",
            "RX antenna" => "接收天线",
            "Scan LAN radios" => "扫描局域网电台",
            "Query host" => "查询当前电台",
            "Scanning…" => "扫描中…",
            "Discovered radios" => "发现的 FlexRadio 电台",
            "Use this radio" => "填入此电台",
            "Use slice" => "使用此 Slice",
            "No radios found on LAN" => "局域网未发现 FlexRadio 电台",
            "PSKReporter Upload" => "PSKReporter 自动上报",
            "Enable PSKReporter" => "开启 PSKReporter 上报",
            "Receiver callsign" => "接收台呼号",
            "Receiver grid" => "接收台网格",
            "Antenna info" => "天线说明",
            "Interval (sec)" => "上报间隔（秒）",
            "Fallback dial (MHz)" => "备用频率 (MHz)",
            "Flush now" => "立即上传",
            "Uploading…" => "上传中…",
            "Pending" => "待传",
            "Uploaded" => "已传",
            "Last upload" => "上次上传",
            "Follow Rig" => "跟随主程序",
            "Control On" => "控频中",
            "FT8 Band" => "FT8 波段",
            "Freq (MHz)" => "频率 (MHz)",
            "Tune" => "调谐",
            "Mode" => "电台模式",
            "RF Gain" => "RF 增益",
            "Signal" => "信号强度",
            "Peak" => "峰值",
            "Refresh radio state" => "刷新电台状态",
            "Exp. enhance" => "实验增强",
            "Flex not configured" => "未配置 FlexRadio",
            "Configure FlexRadio…" => "配置 FlexRadio…",
            "Frequency & mode locked to follow SmartSDR/WSJT-X. Click to unlock tuning. RX Antenna, RF Gain, and Decode Profile remain adjustable." => "频率与模式已锁定为跟随主程序（不会与 SmartSDR / WSJT-X / JTDX 抢占控频）。点击解锁；接收天线、RF 增益与解码模式始终可调。",
            "Frequency & mode control unlocked. Click to lock back to follow-only mode." => "已解锁频率与模式控制。点击可恢复为“跟随主程序”只读模式。",
            "FlexRadio port must be an integer from 1 to 65535" => "FlexRadio 端口必须为 1 至 65535 的整数",
            "DAX channel must be between 1 and 8" => "DAX 通道必须为 1 至 8",
            "Standalone frequency must be between 0.03 and 60.0 MHz" => "独立模式频率必须在 0.03 至 60.0 MHz 之间",
            "Standalone RX antenna is required" => "请填写独立模式接收天线",
            "PSKReporter port must be an integer from 1 to 65535" => "PSKReporter 端口必须为 1 至 65535 的整数",
            "PSKReporter upload interval must be between 60 and 1800 seconds" => "PSKReporter 上报间隔必须在 60 至 1800 秒之间",
            "Fallback dial frequency must be a valid MHz number" => "备用频率必须为有效的 MHz 数值",
            "PSKReporter requires a receiver callsign" => "开启 PSKReporter 需要填写接收台呼号（或在通用页设置本站呼号）",
            "PSKReporter requires a receiver grid locator" => "开启 PSKReporter 需要填写接收台网格（或在通用页设置本站网格）",
            "PSKReporter host is required" => "请填写 PSKReporter 主机地址",
            _ => english,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn auto_follows_system_language_with_an_english_fallback() {
        for tag in [
            "zh",
            "zh-CN",
            "zh-Hans-CN",
            "zh-Hant-TW",
            "zh_HK.UTF-8",
            "ZH-cn",
        ] {
            assert_eq!(Language::Auto.resolve(Some(tag)), Locale::Chinese, "{tag}");
        }
        for tag in [
            None,
            Some(""),
            Some("en-US"),
            Some("ja-JP"),
            Some("C"),
            Some("zhx"),
        ] {
            assert_eq!(Language::Auto.resolve(tag), Locale::English);
            assert_eq!(Language::Chinese.resolve(tag), Locale::Chinese);
        }
        assert_eq!(Language::English.resolve(Some("zh-CN")), Locale::English);
    }

    #[test]
    fn persisted_choices_round_trip_and_old_settings_default_to_auto() {
        for language in Language::ALL {
            assert_eq!(Language::parse(language.as_str()), language);
        }
        for value in ["", "unknown", "auto"] {
            assert_eq!(Language::parse(value), Language::Auto);
        }
    }
}

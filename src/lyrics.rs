//! LRC 歌词解析与定位。

#[derive(Clone, Debug)]
pub struct LyricLine {
    pub time: f64,
    pub text: String,
}

#[derive(Clone, Debug, Default)]
pub struct Lyrics {
    /// 是否带时间标签（可同步高亮）。
    pub synced: bool,
    pub lines: Vec<LyricLine>,
}

impl Lyrics {
    /// 当前时间应高亮的行。未同步或无歌词时返回 `None`。
    pub fn index_at(&self, secs: f64) -> Option<usize> {
        if !self.synced || self.lines.is_empty() {
            return None;
        }
        let at = secs + 0.15;
        let n = self.lines.partition_point(|l| l.time <= at);
        if n == 0 { None } else { Some(n - 1) }
    }
}

pub fn parse(raw: &str) -> Lyrics {
    let raw = raw.strip_prefix('\u{feff}').unwrap_or(raw);

    // 先找全局 offset（毫秒）。
    let mut offset_secs = 0.0f64;
    for line in raw.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("[offset:") {
            if let Some(end) = rest.find(']') {
                if let Ok(ms) = rest[..end].trim().parse::<f64>() {
                    offset_secs = ms / 1000.0;
                }
            }
        }
    }

    let mut timed: Vec<LyricLine> = Vec::new();
    let mut plain: Vec<String> = Vec::new();

    for line in raw.lines() {
        let line = line.trim_end_matches('\r').trim();
        if line.is_empty() {
            continue;
        }
        let mut rest = line;
        let mut times: Vec<f64> = Vec::new();
        let mut meta_only = false;
        while let Some(stripped) = rest.strip_prefix('[') {
            let Some(end) = stripped.find(']') else { break };
            let tag = &stripped[..end];
            if let Some(t) = parse_time_tag(tag) {
                times.push(t);
                rest = &stripped[end + 1..];
            } else if is_meta_tag(tag) {
                meta_only = true;
                rest = "";
                break;
            } else {
                // 不是时间也不是元信息标签：整行当普通文本处理。
                break;
            }
        }
        if meta_only {
            continue;
        }
        if times.is_empty() {
            let text = rest.trim();
            if !text.is_empty() {
                plain.push(text.to_string());
            }
        } else {
            let text = rest.trim().to_string();
            for t in times {
                timed.push(LyricLine {
                    time: (t + offset_secs).max(0.0),
                    text: text.clone(),
                });
            }
        }
    }

    if !timed.is_empty() {
        timed.retain(|l| !l.text.is_empty());
        timed.sort_by(|a, b| a.time.total_cmp(&b.time));
        // 同一时间重复行去重
        let mut dedup: Vec<LyricLine> = Vec::with_capacity(timed.len());
        for line in timed {
            if let Some(last) = dedup.last() {
                if (last.time - line.time).abs() < 1e-6 && last.text == line.text {
                    continue;
                }
            }
            dedup.push(line);
        }
        if !dedup.is_empty() {
            return Lyrics { synced: true, lines: dedup };
        }
    }

    let lines = plain
        .into_iter()
        .map(|text| LyricLine { time: 0.0, text })
        .collect();
    Lyrics { synced: false, lines }
}

fn is_meta_tag(tag: &str) -> bool {
    let lower = tag.to_ascii_lowercase();
    for key in ["ti:", "ar:", "al:", "by:", "re:", "ve:", "length:", "offset:", "tool:", "au:"] {
        if lower.starts_with(key) {
            return true;
        }
    }
    false
}

/// `mm:ss`、`mm:ss.xx`、`mm:ss.xxx`、`mm:ss:xx`。
fn parse_time_tag(tag: &str) -> Option<f64> {
    let mut parts = tag.split([':', '.']);
    let mm_str = parts.next()?.trim();
    let ss_str = parts.next()?.trim();
    if mm_str.is_empty() || ss_str.is_empty() {
        return None;
    }
    if !mm_str.chars().all(|c| c.is_ascii_digit()) || !ss_str.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let mm: f64 = mm_str.parse().ok()?;
    let ss: f64 = ss_str.parse().ok()?;
    let frac = match parts.next() {
        Some(f) => {
            let digits: String = f.chars().take_while(|c| c.is_ascii_digit()).collect();
            if digits.is_empty() {
                0.0
            } else {
                let v: f64 = digits.parse().ok()?;
                v / 10f64.powi(digits.len() as i32)
            }
        }
        None => 0.0,
    };
    Some(mm * 60.0 + ss + frac)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_basic_lrc() {
        let l = parse("[ti:七里香]\n[ar:周杰伦]\n[00:00.00]词：方文山\n[00:28.50]窗外的麻雀\n[01:02.123]在电线杆上多嘴\n");
        assert!(l.synced);
        assert_eq!(l.lines.len(), 3);
        assert_eq!(l.lines[1].text, "窗外的麻雀");
        assert!((l.lines[1].time - 28.5).abs() < 1e-6);
        assert!((l.lines[2].time - 62.123).abs() < 1e-6);
        assert_eq!(l.index_at(27.0), Some(0));
        assert_eq!(l.index_at(29.0), Some(1));
        assert_eq!(l.index_at(100.0), Some(2));
    }

    #[test]
    fn multi_timestamp_line() {
        let l = parse("[00:10.00][00:30.00]重复句\n[00:20.00]中间\n");
        assert_eq!(l.lines.len(), 3);
        assert_eq!(l.lines[0].time, 10.0);
        assert_eq!(l.lines[1].time, 20.0);
        assert_eq!(l.lines[2].time, 30.0);
        assert_eq!(l.lines[2].text, "重复句");
    }

    #[test]
    fn offset_and_plain() {
        let l = parse("[offset:500]\n[00:10.00]一句\n");
        assert!((l.lines[0].time - 10.5).abs() < 1e-6);
        let p = parse("第一行\n第二行\n");
        assert!(!p.synced);
        assert_eq!(p.lines.len(), 2);
        assert_eq!(p.index_at(10.0), None);
    }

    #[test]
    fn extra_text_after_time_tag() {
        let l = parse("[00:01.5][补充]歌词\n");
        // 时间标签后紧跟的 [补充] 不是合法时间，整段保留为文本
        assert_eq!(l.lines.len(), 1);
        assert_eq!(l.lines[0].time, 1.5);
        assert_eq!(l.lines[0].text, "[补充]歌词");
    }
}

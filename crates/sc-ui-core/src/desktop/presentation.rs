use super::*;

pub const TOAST_DURATION: Duration = Duration::from_secs(4);
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Notice {
    Error,
    Copied,
    Batch,
    Info,
}

pub struct Toast {
    pub kind: Notice,
    pub text: String,
    pub expires: Instant,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Connection {
    Online,
    Paused,
    Offline,
    Error,
}

pub fn status(runtime: &RuntimeStatus) -> (Connection, &'static str) {
    use Connection::*;
    match runtime.state {
        SessionState::VaultLocked => (Paused, "加密空间已锁定"),
        SessionState::VaultPendingApproval => (Paused, "等待管理员审批"),
        _ if runtime.error.is_some() => (Error, "连接异常"),
        SessionState::Unpaired => (Offline, "尚未配对"),
        _ if runtime.paused => (Paused, "同步已暂停"),
        _ if runtime.online => (Online, "已连接"),
        _ => (Offline, "离线"),
    }
}

pub fn empty(filtered: bool) -> (&'static str, &'static str) {
    if filtered {
        ("未找到匹配记录", "试试其他关键词，或切换到「全部」")
    } else {
        ("暂无剪贴板记录", "复制文字或图片后，记录将出现在这里")
    }
}

const MIB: u64 = 1024 * 1024;
const SCALE: u64 = 10_000_000;

// Seven fractional digits distinguish adjacent byte values, including old
// non-integral limits. Split the number so u64::MAX still round-trips.
pub(super) fn mib(bytes: u64) -> String {
    let whole = bytes / MIB;
    let fraction = ((bytes % MIB) * SCALE + MIB / 2) / MIB;
    if fraction == 0 {
        return whole.to_string();
    }
    format!("{whole}.{fraction:07}")
        .trim_end_matches('0')
        .into()
}

pub(super) fn bytes(text: &str) -> io::Result<u64> {
    let value = text.trim();
    let (whole, decimal) = value.split_once('.').unwrap_or((value, ""));
    let invalid = || io::Error::other("请填写大于零的文件上限（MiB，最多 7 位小数）");
    if decimal.len() > 7 || !decimal.bytes().all(|b| b.is_ascii_digit()) {
        return Err(invalid());
    }
    let fraction = decimal.parse::<u64>().unwrap_or(0) * 10_u64.pow(7 - decimal.len() as u32);
    whole
        .parse::<u64>()
        .ok()
        .and_then(|n| n.checked_mul(MIB))
        .and_then(|n| n.checked_add((fraction * MIB + SCALE / 2) / SCALE))
        .filter(|n| *n > 0)
        .ok_or_else(invalid)
}

pub fn row_text(row: &HistoryRow, budget: usize) -> (String, String, String) {
    let (first, rest) = row.preview.split_once('\n').unwrap_or((&row.preview, ""));
    let custom = row.title.as_deref().filter(|s| !s.is_empty());
    let title = custom.unwrap_or(first);
    let file = row.kind == HistoryKind::File;
    let title = if file {
        trim_middle(title, budget)
    } else {
        title.to_owned()
    };
    let mut body = if custom.is_some() {
        row.preview.clone()
    } else {
        rest.to_owned()
    };
    for tag in &row.tags {
        body.push_str("  #");
        body.push_str(tag);
    }
    let kind = match row.kind {
        HistoryKind::Text if row.is_link => "链接",
        HistoryKind::Text => "文本",
        HistoryKind::Image => "图片",
        HistoryKind::File if row.is_tree => "文件夹",
        HistoryKind::File => "文件",
    };
    let age = now_ms().saturating_sub(row.accessed_at_ms).max(0) / 60_000;
    let time = match age {
        0 => "刚刚".into(),
        1..60 => format!("{age} 分钟前"),
        60..1440 => format!("{} 小时前", age / 60),
        _ => format!("{} 天前", age / 1440),
    };
    let mut badge = String::new();
    if row.pinned {
        badge.push_str("↑ ");
    }
    if row.starred {
        badge.push_str("★ ");
    }
    badge.push_str(kind);
    if row.kind != HistoryKind::Text {
        let tenth = row.size_bytes.saturating_mul(10).div_ceil(MIB);
        badge.push_str(&format!(" · {}.{} MiB", tenth / 10, tenth % 10));
    }
    if body.trim().is_empty() {
        body = time;
    } else {
        badge.push_str(" · ");
        badge.push_str(&time);
    }
    (title, body, badge)
}

pub(super) fn compact(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Disclosure {
    joining: bool,
    pub(super) legacy: bool,
    pub(super) encrypted: bool,
    pairing: bool,
}

impl Screen {
    pub fn disclosure(&self) -> Disclosure {
        let uri = compact(self.text(Field::Uri));
        let has = |s| uri.split(['?', '&']).any(|f| f == s);
        let modern = has("v=2");
        let joining = self.page == Page::Join;
        let encrypted = if joining && modern {
            has("mode=encrypted")
        } else {
            self.checked(Field::Encrypted) || self.runtime.state == SessionState::PlainReady
        };
        Disclosure {
            joining,
            legacy: joining && !modern,
            encrypted,
            pairing: matches!(self.page, Page::Join | Page::Create),
        }
    }
}

impl Disclosure {
    pub fn visible(self, element: &Element) -> bool {
        if !self.pairing {
            return true;
        }
        match element {
            Element::Check(Field::Encrypted, ..) => self.legacy || !self.joining,
            Element::Input(Field::Admin, ..) => self.legacy && self.encrypted,
            Element::Input(Field::Password, ..) | Element::Check(Field::Remember, ..) => {
                self.encrypted
            }
            _ => true,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_file_limits_round_trip() {
        for n in [1, 1024, MIB - 1, 16 * MIB, u64::MAX] {
            assert_eq!(bytes(&mib(n)).ok(), Some(n));
        }
        assert_eq!(mib(16 * MIB), "16");
        assert_eq!(bytes(" 1.5 ").ok(), Some(MIB + MIB / 2));
        for bad in [
            "0",
            "1.2.3",
            "-1",
            "NaN",
            "18446744073709551615",
            "1.00000001",
        ] {
            assert!(bytes(bad).is_err());
        }
    }
}

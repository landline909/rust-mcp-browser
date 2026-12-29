//! Download records for the RMB Shell downloads window.
//!
//! Only in-memory (the files themselves live on disk in the download folder); the list is
//! filled from CEF's DownloadHandler callbacks and shown by the downloads window.

use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct Item {
    pub id: u32,
    pub name: String,
    pub path: String,
    pub url: String,
    pub received: i64,
    pub total: i64,
    pub percent: i32,
    /// "downloading" | "paused" | "done" | "canceled" | "interrupted"
    pub state: String,
}

pub fn human_size(bytes: i64) -> String {
    if bytes < 0 {
        return "未知大小".to_string();
    }
    const KB: f64 = 1024.0;
    let b = bytes as f64;
    if b < KB {
        format!("{bytes} B")
    } else if b < KB * KB {
        format!("{:.1} KB", b / KB)
    } else if b < KB * KB * KB {
        format!("{:.1} MB", b / (KB * KB))
    } else {
        format!("{:.2} GB", b / (KB * KB * KB))
    }
}

pub fn status_text(it: &Item) -> String {
    match it.state.as_str() {
        "done" => format!("已完成 · {}", human_size(it.total.max(it.received))),
        "canceled" => "已取消".to_string(),
        "interrupted" => "下载中断".to_string(),
        "paused" => {
            if it.total > 0 {
                format!("已暂停 {}%", it.percent)
            } else {
                "已暂停".to_string()
            }
        }
        _ => {
            if it.total > 0 {
                format!(
                    "下载中 {}% · {} / {}",
                    it.percent,
                    human_size(it.received),
                    human_size(it.total)
                )
            } else {
                format!("下载中 · {}", human_size(it.received))
            }
        }
    }
}

/// One-line text for the bottom download bar (0.7.40): progress while downloading, then
/// "已下载：…" with the size once complete so a click on a download link never looks silent.
pub fn bar_text(it: &Item) -> String {
    match it.state.as_str() {
        "done" => format!(
            "已下载：{}（{}）",
            it.name,
            human_size(it.total.max(it.received))
        ),
        "canceled" => format!("已取消下载：{}", it.name),
        "interrupted" => format!("下载中断：{}", it.name),
        "paused" => {
            if it.total > 0 {
                format!("已暂停：{}（{}%）", it.name, it.percent)
            } else {
                format!("已暂停：{}", it.name)
            }
        }
        _ => {
            if it.total > 0 {
                format!("正在下载：{}（{}%）", it.name, it.percent)
            } else {
                format!("正在下载：{}（{}）", it.name, human_size(it.received))
            }
        }
    }
}

/// Insert or replace the record for `item.id`, keeping the newest download first.
pub fn upsert(list: &mut Vec<Item>, item: Item) {
    if let Some(pos) = list.iter().position(|x| x.id == item.id) {
        list[pos] = item;
    } else {
        list.insert(0, item);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_status() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(1536), "1.5 KB");
        assert_eq!(human_size(5 * 1024 * 1024), "5.0 MB");
        let it = Item {
            id: 1,
            name: "a.exe".into(),
            state: "downloading".into(),
            received: 1024 * 1024,
            total: 4 * 1024 * 1024,
            percent: 25,
            ..Default::default()
        };
        assert!(status_text(&it).contains("25%"));
        let done = Item {
            state: "done".into(),
            received: 2048,
            total: 2048,
            ..it.clone()
        };
        assert_eq!(status_text(&done), "已完成 · 2.0 KB");
    }

    #[test]
    fn bar_text_covers_every_state() {
        let base = Item {
            id: 1,
            name: "模板.xlsx".into(),
            total: 4096,
            received: 1024,
            percent: 25,
            ..Default::default()
        };
        assert_eq!(
            bar_text(&Item { state: "downloading".into(), ..base.clone() }),
            "正在下载：模板.xlsx（25%）"
        );
        assert_eq!(
            bar_text(&Item { state: "downloading".into(), total: 0, received: 512, ..base.clone() }),
            "正在下载：模板.xlsx（512 B）"
        );
        assert_eq!(
            bar_text(&Item { state: "done".into(), received: 4096, ..base.clone() }),
            "已下载：模板.xlsx（4.0 KB）"
        );
        assert_eq!(
            bar_text(&Item { state: "paused".into(), ..base.clone() }),
            "已暂停：模板.xlsx（25%）"
        );
        assert_eq!(
            bar_text(&Item { state: "interrupted".into(), ..base.clone() }),
            "下载中断：模板.xlsx"
        );
        assert_eq!(
            bar_text(&Item { state: "canceled".into(), ..base.clone() }),
            "已取消下载：模板.xlsx"
        );
    }

    #[test]
    fn upsert_puts_newest_first_and_updates_in_place() {
        let mut v = Vec::new();
        upsert(&mut v, Item { id: 1, percent: 10, ..Default::default() });
        upsert(&mut v, Item { id: 2, percent: 5, ..Default::default() });
        assert_eq!(v.iter().map(|i| i.id).collect::<Vec<_>>(), vec![2, 1]);
        upsert(&mut v, Item { id: 1, percent: 90, ..Default::default() });
        assert_eq!(v.iter().map(|i| i.id).collect::<Vec<_>>(), vec![2, 1]);
        assert_eq!(v[1].percent, 90);
    }
}

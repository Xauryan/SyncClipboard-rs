use anyhow::{Context, Result, ensure};
use sc_ipc::IpcRequest as Request;
use sc_model::{HistoryFilter, HistoryKind, HistoryPage, HistoryQuery, ItemId, RecordPatch};

fn flag(s: Option<String>) -> Result<bool> {
    match s.as_deref() {
        Some("on") => Ok(true),
        Some("off") => Ok(false),
        _ => anyhow::bail!("expected on or off"),
    }
}

pub fn parse(command: &str, args: &mut impl Iterator<Item = String>) -> Result<Request> {
    if command == "search" || command == "history" {
        let mut q = HistoryQuery::default();
        if command == "search" {
            q.text = args.next().context("expected keyword")?;
        }
        let mut filter = HistoryFilter::default();
        while let Some(option) = args.next() {
            match option.as_str() {
                "--type" => {
                    filter.kind = Some(match args.next().as_deref() {
                        Some("text") => HistoryKind::Text,
                        Some("image") => HistoryKind::Image,
                        Some("file") => HistoryKind::File,
                        _ => anyhow::bail!("expected text, image or file"),
                    })
                }
                "--starred" => filter.starred = Some(true),
                "--pinned" => filter.pinned = Some(true),
                "--deleted" => filter.deleted = true,
                "--tag" => filter.tag = Some(args.next().context("expected tag")?),
                "--limit" => q.limit = args.next().context("expected limit")?.parse()?,
                "--after" => {
                    q.after = Some(serde_json::from_str(
                        &args.next().context("expected JSON cursor")?,
                    )?)
                }
                "--json" => (),
                _ => anyhow::bail!("unknown filter {option}"),
            }
        }
        q.filter = filter;
        return Ok(Request::Query(q));
    }
    let mut id = [0; 32];
    hex::decode_to_slice(args.next().context("expected item ID")?, &mut id)?;
    let item_id = ItemId(id);
    if command == "thumbnail" {
        return Ok(Request::Thumbnail(item_id));
    }
    if command == "activate" {
        let expected_head_rev = args.next().context("expected head revision")?.parse()?;
        let option = args.next();
        ensure!(
            option.as_deref().is_none_or(|s| s == "--plain"),
            "expected --plain"
        );
        return Ok(Request::Activate {
            item_id,
            expected_head_rev: Some(expected_head_rev),
            plain_text_only: option.is_some(),
        });
    }
    let expected_record_rev = args.next().context("expected record revision")?.parse()?;
    let mut patch = RecordPatch::default();
    match command {
        "star" => patch.starred = Some(flag(args.next())?),
        "pin" => patch.pinned = Some(flag(args.next())?),
        "title" => patch.title = Some(args.next().context("expected title")?),
        "tags" => patch.tags = Some(args.collect()),
        "delete" | "restore" => patch.deleted = Some(command == "delete"),
        _ => anyhow::bail!("unknown command"),
    }
    Ok(Request::Patch {
        item_id,
        expected_record_rev,
        patch,
    })
}

pub fn print_page(page: HistoryPage) -> Result<()> {
    let mut data = serde_json::to_value(&page)?;
    for (encoded, row) in data["rows"]
        .as_array_mut()
        .context("expected array")?
        .iter_mut()
        .zip(page.rows)
    {
        encoded["item_id"] = hex::encode(row.item_id.0).into();
    }
    println!("{data}");
    Ok(())
}

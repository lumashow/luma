/// One unit, no "ago": a column of these reads at a glance where a column of
/// dates has to be parsed.
pub(crate) fn relative_age(timestamp: &str) -> String {
    let Some(then) = parse_utc(timestamp) else {
        return local_date(timestamp);
    };
    let elapsed = chrono::Utc::now().signed_duration_since(then);
    let minutes = elapsed.num_minutes().max(0);
    let hours = minutes / 60;
    let days = hours / 24;
    if minutes < 1 {
        "now".into()
    } else if hours < 1 {
        format!("{minutes}m")
    } else if days < 1 {
        format!("{hours}h")
    } else if days < 14 {
        format!("{days}d")
    } else if days < 60 {
        format!("{}w", days / 7)
    } else if days < 365 {
        format!("{}mo", days / 30)
    } else {
        format!("{}y", days / 365)
    }
}

/// Rows written by the app carry RFC 3339; rows whose column took SQLite's
/// `CURRENT_TIMESTAMP` default carry `YYYY-MM-DD HH:MM:SS`, which is UTC with
/// the offset left off. Reading only the first spells every score's age as a
/// date — which is how this was found.
fn parse_utc(timestamp: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    use chrono::TimeZone as _;
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(timestamp) {
        return Some(parsed.with_timezone(&chrono::Utc));
    }
    let naive = chrono::NaiveDateTime::parse_from_str(timestamp, "%Y-%m-%d %H:%M:%S").ok()?;
    chrono::Utc.from_local_datetime(&naive).single()
}

pub(crate) fn local_date(timestamp: &str) -> String {
    let date = timestamp.get(..10).unwrap_or(timestamp);
    let mut parts = date.split('-');
    match (parts.next(), parts.next(), parts.next()) {
        (Some(year), Some(month), Some(day)) if year.len() == 4 => format!(
            "{}/{}/{year}",
            month.trim_start_matches('0'),
            day.trim_start_matches('0')
        ),
        _ => date.to_string(),
    }
}

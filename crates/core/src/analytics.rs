//! Creator Analytics data model and API response parsers (YouTube, TikTok, Instagram, Facebook).
use crate::date::Date;
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Platform {
    #[default]
    YouTube,
    TikTok,
    Instagram,
    Facebook,
}

impl Platform {
    pub const ALL: [Platform; 4] = [Platform::YouTube, Platform::TikTok, Platform::Instagram, Platform::Facebook];

    pub fn name(self) -> &'static str {
        match self {
            Platform::YouTube => "YouTube",
            Platform::TikTok => "TikTok",
            Platform::Instagram => "Instagram",
            Platform::Facebook => "Facebook",
        }
    }

    pub fn short(self) -> &'static str {
        match self {
            Platform::YouTube => "YT",
            Platform::TikTok => "TT",
            Platform::Instagram => "IG",
            Platform::Facebook => "FB",
        }
    }

    pub fn color(self) -> u32 {
        match self {
            Platform::YouTube => 0xFF3B30,
            Platform::TikTok => 0x25F4EE,
            Platform::Instagram => 0xE1306C,
            Platform::Facebook => 0x3B82F6,
        }
    }

    pub fn studio_url(self) -> &'static str {
        match self {
            Platform::YouTube => "https://studio.youtube.com",
            Platform::TikTok => "https://www.tiktok.com/tiktokstudio",
            Platform::Instagram => "https://business.facebook.com/latest/insights",
            Platform::Facebook => "https://business.facebook.com/latest/insights",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct PostPerf {
    pub id: String,
    pub platform: Platform,
    pub title: String,
    pub url: String,
    pub thumb: Option<String>,
    pub thumb_file: Option<String>,
    pub views: u64,
    pub likes: u64,
    pub comments: u64,
    pub shares: u64,
    pub published: String,
    pub published_ts: i64,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChannelStats {
    pub platform: Platform,
    pub handle: String,
    pub url: String,
    #[serde(default)]
    pub avatar: Option<String>,
    #[serde(default)]
    pub avatar_file: Option<String>,
    pub followers: u64,
    pub total_views: u64,
    pub total_likes: u64,
    pub video_count: u64,
    pub recent: Vec<PostPerf>,
    pub error: Option<String>,
    pub updated_at: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub channels: Vec<ChannelStats>,
}

/// Locally saved TikTok OAuth tokens (never stored in config.toml or shared).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TikTokTokens {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at: i64,
}

impl Snapshot {
    pub fn total_views(&self, filter: Option<Platform>) -> u64 {
        self.channels.iter().filter(|c| filter.is_none_or(|p| c.platform == p)).map(|c| if c.total_views > 0 { c.total_views } else { c.recent.iter().map(|p| p.views).sum() }).sum()
    }

    pub fn total_followers(&self, filter: Option<Platform>) -> u64 {
        self.channels.iter().filter(|c| filter.is_none_or(|p| c.platform == p)).map(|c| c.followers).sum()
    }

    pub fn total_likes(&self, filter: Option<Platform>) -> u64 {
        self.channels.iter().filter(|c| filter.is_none_or(|p| c.platform == p)).map(|c| if c.total_likes > 0 { c.total_likes } else { c.recent.iter().map(|p| p.likes).sum() }).sum()
    }

    pub fn latest_posts(&self, filter: Option<Platform>) -> Vec<&PostPerf> {
        let mut posts: Vec<&PostPerf> = self.channels.iter().filter(|c| filter.is_none_or(|p| c.platform == p)).flat_map(|c| c.recent.iter()).collect();
        posts.sort_by(|a, b| b.published_ts.cmp(&a.published_ts).then_with(|| b.views.cmp(&a.views)));
        posts
    }
}

/// Format large counts compactly: `950` -> `"950"`, `1_250` -> `"1.3K"`, `1_520_000` -> `"1.5M"`.
pub fn compact(n: u64) -> String {
    let format_unit = |val: f64, suffix: char| {
        let s = format!("{val:.1}");
        match s.strip_suffix(".0") {
            Some(whole) => format!("{whole}{suffix}"),
            None => format!("{s}{suffix}"),
        }
    };
    if n >= 1_000_000_000 {
        format_unit(n as f64 / 1_000_000_000.0, 'B')
    } else if n >= 1_000_000 {
        format_unit(n as f64 / 1_000_000.0, 'M')
    } else if n >= 1_000 {
        format_unit(n as f64 / 1_000.0, 'K')
    } else {
        n.to_string()
    }
}

/// Classify a user-entered YouTube channel handle, URL, or ID into `(query_param, query_value)`.
pub fn youtube_channel_query(input: &str) -> (&'static str, String) {
    let mut s = input.trim();
    for prefix in ["https://", "http://"] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
        }
    }
    for prefix in ["www.", "m."] {
        if let Some(rest) = s.strip_prefix(prefix) {
            s = rest;
        }
    }
    if let Some(rest) = s.strip_prefix("youtube.com/") {
        s = rest;
    }
    if let Some(rest) = s.strip_prefix("channel/") {
        s = rest;
    }
    let seg = s.split(['/', '?', '#']).next().unwrap_or("").trim();
    if seg.starts_with("UC") && seg.len() >= 20 && seg.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-') {
        ("id", seg.to_string())
    } else {
        let handle = seg.trim_start_matches('@');
        ("forHandle", format!("@{handle}"))
    }
}

fn num(v: &Value) -> u64 {
    v.as_u64().or_else(|| v.as_str().and_then(|s| s.parse().ok())).unwrap_or(0)
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn parse_iso(raw: &str) -> (String, i64) {
    let Some((date_s, rest)) = raw.split_once('T') else {
        let date = raw.get(..10).unwrap_or(raw);
        let ts = Date::parse(date).map_or(0, |d| d.days() * 86_400);
        return (date.to_string(), ts);
    };
    let Some(date) = Date::parse(date_s) else {
        return (date_s.to_string(), 0);
    };
    let mut parts = rest.trim_end_matches('Z').split([':', '+', '-', '.']);
    let h = parts.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
    let m = parts.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
    let s = parts.next().and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
    (date_s.to_string(), date.days() * 86_400 + h * 3600 + m * 60 + s)
}

/// Format unix timestamp seconds into `"YYYY-MM-DD"`.
pub fn format_unix_date(ts: i64) -> String {
    Date::from_days(ts.div_euclid(86_400)).key()
}

/// Parse YouTube `channels?part=snippet,statistics,contentDetails` JSON.
/// Returns `(ChannelStats, uploads_playlist_id)`.
pub fn parse_youtube_channel(json: &str) -> Option<(ChannelStats, String)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let item = v.get("items")?.as_array()?.first()?;
    let id = text(item, "id");
    let snippet = &item["snippet"];
    let stats = &item["statistics"];
    let custom = text(snippet, "customUrl");
    let handle = if !custom.is_empty() { custom } else { text(snippet, "title") };
    let url = if !id.is_empty() { format!("https://www.youtube.com/channel/{id}") } else { Platform::YouTube.studio_url().into() };
    let thumbs = &snippet["thumbnails"];
    let avatar = thumbs["medium"]["url"].as_str().or_else(|| thumbs["high"]["url"].as_str()).or_else(|| thumbs["default"]["url"].as_str()).filter(|s| !s.is_empty()).map(String::from);
    let uploads = item["contentDetails"]["relatedPlaylists"]["uploads"].as_str().unwrap_or("").to_string();
    Some((
        ChannelStats {
            platform: Platform::YouTube,
            handle,
            url,
            avatar,
            avatar_file: None,
            followers: num(&stats["subscriberCount"]),
            total_views: num(&stats["viewCount"]),
            total_likes: 0,
            video_count: num(&stats["videoCount"]),
            recent: vec![],
            error: None,
            updated_at: 0,
        },
        uploads,
    ))
}

/// Parse YouTube `playlistItems?part=contentDetails` JSON into video IDs.
pub fn parse_youtube_playlist_ids(json: &str) -> Vec<String> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    v["items"].as_array().into_iter().flatten().filter_map(|i| i["contentDetails"]["videoId"].as_str().map(String::from)).collect()
}

/// Parse YouTube `videos?part=snippet,statistics` JSON into `Vec<PostPerf>`.
pub fn parse_youtube_videos(json: &str) -> Vec<PostPerf> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    v["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = text(item, "id");
            if id.is_empty() {
                return None;
            }
            let snippet = &item["snippet"];
            let stats = &item["statistics"];
            let thumbs = &snippet["thumbnails"];
            let thumb = thumbs["medium"]["url"].as_str().or_else(|| thumbs["high"]["url"].as_str()).or_else(|| thumbs["default"]["url"].as_str()).map(String::from);
            let (published, published_ts) = parse_iso(&text(snippet, "publishedAt"));
            let title = text(snippet, "title");
            Some(PostPerf {
                url: format!("https://www.youtube.com/watch?v={id}"),
                title: if title.is_empty() { "YouTube Video".into() } else { title },
                id,
                platform: Platform::YouTube,
                thumb,
                thumb_file: None,
                views: num(&stats["viewCount"]),
                likes: num(&stats["likeCount"]),
                comments: num(&stats["commentCount"]),
                shares: 0,
                published,
                published_ts,
            })
        })
        .collect()
}

/// Parse TikTok `v2/oauth/token/` response JSON.
pub fn parse_tiktok_token(json: &str) -> Option<(String, String, i64)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let root = v.get("data").unwrap_or(&v);
    let access = root.get("access_token")?.as_str()?.to_string();
    if access.is_empty() {
        return None;
    }
    let refresh = root.get("refresh_token").and_then(Value::as_str).unwrap_or("").to_string();
    let expires_in = root.get("expires_in").and_then(Value::as_i64).unwrap_or(86_400);
    Some((access, refresh, expires_in))
}

/// Parse TikTok `v2/user/info/` response JSON.
pub fn parse_tiktok_user(json: &str) -> Option<ChannelStats> {
    let v: Value = serde_json::from_str(json).ok()?;
    let u = v["data"].get("user")?;
    let uname = text(u, "username");
    let display = text(u, "display_name");
    let handle = if !uname.is_empty() {
        format!("@{}", uname.trim_start_matches('@'))
    } else if !display.is_empty() {
        display
    } else {
        "TikTok".into()
    };
    let deep = text(u, "profile_deep_link");
    let url = if !deep.is_empty() {
        deep
    } else if !uname.is_empty() {
        format!("https://www.tiktok.com/@{}", uname.trim_start_matches('@'))
    } else {
        Platform::TikTok.studio_url().into()
    };
    let avatar = u.get("avatar_url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    Some(ChannelStats {
        platform: Platform::TikTok,
        handle,
        url,
        avatar,
        avatar_file: None,
        followers: num(&u["follower_count"]),
        total_views: 0,
        total_likes: num(&u["likes_count"]),
        video_count: num(&u["video_count"]),
        recent: vec![],
        error: None,
        updated_at: 0,
    })
}

/// Parse TikTok `v2/video/list/` response JSON.
pub fn parse_tiktok_videos(json: &str) -> Vec<PostPerf> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    v["data"]["videos"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item.get("id").and_then(|x| x.as_str().map(String::from).or_else(|| x.as_u64().map(|n| n.to_string())))?;
            let title = {
                let t = text(item, "title");
                let d = text(item, "video_description");
                if !t.trim().is_empty() {
                    t.trim().to_string()
                } else if !d.trim().is_empty() {
                    d.trim().to_string()
                } else {
                    "TikTok Video".into()
                }
            };
            let share_url = text(item, "share_url");
            let url = if !share_url.is_empty() { share_url } else { Platform::TikTok.studio_url().into() };
            let thumb = item.get("cover_image_url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
            let ts = item.get("create_time").and_then(Value::as_i64).unwrap_or(0);
            let published = if ts > 0 { format_unix_date(ts) } else { String::new() };
            Some(PostPerf {
                id,
                platform: Platform::TikTok,
                title,
                url,
                thumb,
                thumb_file: None,
                views: num(&item["view_count"]),
                likes: num(&item["like_count"]),
                comments: num(&item["comment_count"]),
                shares: num(&item["share_count"]),
                published,
                published_ts: ts,
            })
        })
        .collect()
}

/// Extract a clean human-readable message from raw HTTP / JSON API errors (Meta or TikTok).
pub fn clean_api_error(raw: &str) -> String {
    if let Some(idx) = raw.find('{') {
        if let Ok(v) = serde_json::from_str::<Value>(&raw[idx..]) {
            if let Some(msg) = v["error"]["message"].as_str().filter(|s| !s.trim().is_empty()) {
                let code = v["error"]["code"].as_str().unwrap_or("");
                return if !code.is_empty() && !msg.starts_with(code) { format!("{code}: {}", msg.trim()) } else { msg.trim().to_string() };
            }
            if let Some(msg) = v["error_description"].as_str().filter(|s| !s.trim().is_empty()) {
                return msg.trim().to_string();
            }
        }
    }
    raw.lines().next().unwrap_or(raw).trim().to_string()
}

/// Parse Meta Graph API Facebook Page JSON. Returns `(ChannelStats, optional_ig_business_id)`.
pub fn parse_meta_page(json: &str) -> Option<(ChannelStats, Option<String>)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let id = text(&v, "id");
    let name = text(&v, "name");
    if id.is_empty() && name.is_empty() {
        return None;
    }
    let followers = num(&v["followers_count"]).max(num(&v["fan_count"]));
    let ig_id = v["instagram_business_account"]["id"].as_str().or_else(|| v["connected_instagram_account"]["id"].as_str()).filter(|s| !s.is_empty()).map(String::from);
    let avatar = v["picture"]["data"]["url"].as_str().filter(|s| !s.is_empty()).map(String::from);
    let url = if !id.is_empty() { format!("https://www.facebook.com/{id}") } else { Platform::Facebook.studio_url().into() };
    Some((
        ChannelStats {
            platform: Platform::Facebook,
            handle: if name.is_empty() { "Facebook Page".into() } else { name },
            url,
            avatar,
            avatar_file: None,
            followers,
            total_views: 0,
            total_likes: 0,
            video_count: 0,
            recent: vec![],
            error: None,
            updated_at: 0,
        },
        ig_id,
    ))
}

/// Parse Meta Graph API `GET /me/accounts` JSON.
/// Prefers the first page linked to an Instagram account.
/// Returns `(page_id, ChannelStats, optional_ig_business_id, optional_page_access_token)`.
pub fn parse_meta_accounts(json: &str) -> Option<(String, ChannelStats, Option<String>, Option<String>)> {
    let v: Value = serde_json::from_str(json).ok()?;
    let arr = v.get("data")?.as_array()?;
    let page = arr
        .iter()
        .find(|p| p["instagram_business_account"]["id"].as_str().is_some_and(|s| !s.is_empty()) || p["connected_instagram_account"]["id"].as_str().is_some_and(|s| !s.is_empty()))
        .or_else(|| arr.first())?;
    let page_id = text(page, "id");
    let page_json = serde_json::to_string(page).ok()?;
    let (ch, ig_id) = parse_meta_page(&page_json)?;
    let page_token = page.get("access_token").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    Some((page_id, ch, ig_id, page_token))
}

/// Parse Meta Graph API `GET /{page_id}/videos` JSON into `Vec<PostPerf>`.
pub fn parse_meta_fb_videos(json: &str) -> Vec<PostPerf> {
    let Ok(v) = serde_json::from_str::<Value>(json) else { return vec![] };
    v["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = text(m, "id");
            if id.is_empty() {
                return None;
            }
            let title = text(m, "title");
            let desc = text(m, "description");
            let title = if !title.trim().is_empty() {
                title.trim().to_string()
            } else if let Some(first) = desc.lines().find(|l| !l.trim().is_empty()) {
                first.trim().to_string()
            } else {
                "Facebook Video".into()
            };
            let permalink = text(m, "permalink_url");
            let url = if permalink.starts_with('/') {
                format!("https://www.facebook.com{permalink}")
            } else if !permalink.is_empty() {
                permalink
            } else {
                format!("https://www.facebook.com/{id}")
            };
            let thumb = m.get("picture").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
            let (published, published_ts) = parse_iso(&text(m, "created_time"));
            Some(PostPerf {
                id,
                platform: Platform::Facebook,
                title,
                url,
                thumb,
                thumb_file: None,
                views: num(&m["views"]),
                likes: num(&m["likes"]["summary"]["total_count"]),
                comments: num(&m["comments"]["summary"]["total_count"]),
                shares: num(&m["shares"]["count"]),
                published,
                published_ts,
            })
        })
        .collect()
}

/// Extract views count from an Instagram media `insights` object (preferring `views`, `plays`, then `reach`).
pub fn parse_meta_ig_insight_views(insights: &Value) -> u64 {
    let Some(items) = insights["data"].as_array() else { return 0 };
    for name in ["views", "plays", "reach"] {
        if let Some(item) = items.iter().find(|i| i["name"].as_str() == Some(name)) {
            if let Some(val) = item["values"].as_array().and_then(|vs| vs.first()).map(|v| num(&v["value"])) {
                if val > 0 {
                    return val;
                }
            }
        }
    }
    0
}

/// Parse Meta Graph API Instagram Professional account + media JSON.
pub fn parse_meta_ig(json: &str) -> Option<ChannelStats> {
    let v: Value = serde_json::from_str(json).ok()?;
    let uname = text(&v, "username");
    let name = text(&v, "name");
    if uname.is_empty() && name.is_empty() {
        return None;
    }
    let handle = if !uname.is_empty() { format!("@{uname}") } else { name };
    let url = if !uname.is_empty() { format!("https://www.instagram.com/{uname}/") } else { Platform::Instagram.studio_url().into() };
    let recent: Vec<PostPerf> = v["media"]["data"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let id = text(m, "id");
            if id.is_empty() {
                return None;
            }
            let caption = text(m, "caption");
            let title = caption.lines().next().unwrap_or("").trim();
            let title = if title.is_empty() { "Instagram Post".into() } else { title.to_string() };
            let thumb = m.get("thumbnail_url").or_else(|| m.get("media_url")).and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
            let permalink = text(m, "permalink");
            let (published, published_ts) = parse_iso(&text(m, "timestamp"));
            Some(PostPerf {
                id,
                platform: Platform::Instagram,
                title,
                url: if permalink.is_empty() { url.clone() } else { permalink },
                thumb,
                thumb_file: None,
                views: parse_meta_ig_insight_views(&m["insights"]).max(num(&m["play_count"])).max(num(&m["views"])),
                likes: num(&m["like_count"]),
                comments: num(&m["comments_count"]),
                shares: num(&m["shares"]),
                published,
                published_ts,
            })
        })
        .collect();
    let avatar = v.get("profile_picture_url").and_then(Value::as_str).filter(|s| !s.is_empty()).map(String::from);
    Some(ChannelStats {
        platform: Platform::Instagram,
        handle,
        url,
        avatar,
        avatar_file: None,
        followers: num(&v["followers_count"]),
        total_views: recent.iter().map(|p| p.views).sum(),
        total_likes: recent.iter().map(|p| p.likes).sum(),
        video_count: num(&v["media_count"]),
        recent,
        error: None,
        updated_at: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compact_formats_counts() {
        assert_eq!(compact(0), "0");
        assert_eq!(compact(950), "950");
        assert_eq!(compact(1_000), "1K");
        assert_eq!(compact(1_250), "1.2K");
        assert_eq!(compact(12_400), "12.4K");
        assert_eq!(compact(1_520_000), "1.5M");
        assert_eq!(compact(2_000_000_000), "2B");
    }

    #[test]
    fn youtube_channel_query_handles_ids_and_handles() {
        assert_eq!(youtube_channel_query("@aimbar"), ("forHandle", "@aimbar".into()));
        assert_eq!(youtube_channel_query("https://www.youtube.com/@aimbar/videos"), ("forHandle", "@aimbar".into()));
        assert_eq!(youtube_channel_query("aimbar"), ("forHandle", "@aimbar".into()));
        assert_eq!(youtube_channel_query("UC1234567890123456789012"), ("id", "UC1234567890123456789012".into()));
        assert_eq!(youtube_channel_query("https://youtube.com/channel/UC1234567890123456789012"), ("id", "UC1234567890123456789012".into()));
    }

    #[test]
    fn parses_youtube_channel_and_videos() {
        let ch_json = r#"{
            "items": [{
                "id": "UC1234567890123456789012",
                "snippet": {"title": "Aimbar", "customUrl": "@aimbar"},
                "statistics": {"viewCount": "45000", "subscriberCount": "1230", "videoCount": "18"},
                "contentDetails": {"relatedPlaylists": {"uploads": "UU1234567890123456789012"}}
            }]
        }"#;
        let (ch, uploads) = parse_youtube_channel(ch_json).unwrap();
        assert_eq!(ch.platform, Platform::YouTube);
        assert_eq!(ch.handle, "@aimbar");
        assert_eq!(ch.total_views, 45_000);
        assert_eq!(ch.followers, 1_230);
        assert_eq!(ch.video_count, 18);
        assert_eq!(uploads, "UU1234567890123456789012");

        let pl_json = r#"{"items":[{"contentDetails":{"videoId":"abc123"}}]}"#;
        assert_eq!(parse_youtube_playlist_ids(pl_json), vec!["abc123"]);

        let v_json = r#"{
            "items": [{
                "id": "abc123",
                "snippet": {
                    "title": "My Short",
                    "publishedAt": "2026-12-30T10:15:00Z",
                    "thumbnails": {"medium": {"url": "https://i.ytimg.com/vi/abc123/mqdefault.jpg"}}
                },
                "statistics": {"viewCount": "9100", "likeCount": "420", "commentCount": "31"}
            }]
        }"#;
        let vids = parse_youtube_videos(v_json);
        assert_eq!(vids.len(), 1);
        assert_eq!(vids[0].views, 9_100);
        assert_eq!(vids[0].likes, 420);
        assert_eq!(vids[0].comments, 31);
        assert_eq!(vids[0].published, "2026-12-30");
    }

    #[test]
    fn parses_tiktok_token_user_and_videos() {
        let tok = r#"{"access_token":"act.123","refresh_token":"rft.456","expires_in":86400}"#;
        assert_eq!(parse_tiktok_token(tok), Some(("act.123".into(), "rft.456".into(), 86_400)));

        let user = r#"{
            "data": {"user": {
                "username": "malik",
                "display_name": "Ali Malik",
                "follower_count": 3400,
                "likes_count": 21000,
                "video_count": 42
            }}
        }"#;
        let ch = parse_tiktok_user(user).unwrap();
        assert_eq!(ch.handle, "@malik");
        assert_eq!(ch.followers, 3_400);
        assert_eq!(ch.total_likes, 21_000);

        let vids = r#"{
            "data": {"videos": [{
                "id": "7123456789",
                "title": "New Edit",
                "share_url": "https://www.tiktok.com/@malik/video/7123456789",
                "cover_image_url": "https://p16.tiktokcdn.com/cover.jpg",
                "view_count": 15200,
                "like_count": 900,
                "comment_count": 40,
                "share_count": 15,
                "create_time": 1767052800
            }]}
        }"#;
        let list = parse_tiktok_videos(vids);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].views, 15_200);
        assert_eq!(list[0].shares, 15);
        assert_eq!(list[0].title, "New Edit");
    }

    #[test]
    fn parses_meta_page_and_ig() {
        let page = r#"{"id":"1001","name":"Aimbar Page","followers_count":820,"instagram_business_account":{"id":"2002"}}"#;
        let (fb, ig_id) = parse_meta_page(page).unwrap();
        assert_eq!(fb.followers, 820);
        assert_eq!(ig_id.as_deref(), Some("2002"));

        let ig = r#"{
            "username": "aimbar.app",
            "followers_count": 1950,
            "media_count": 12,
            "media": {"data": [{
                "id": "m1",
                "caption": "Launch reel\nMore info",
                "permalink": "https://www.instagram.com/reel/m1/",
                "thumbnail_url": "https://cdn.example.com/t.jpg",
                "like_count": 180,
                "comments_count": 12,
                "play_count": 4500,
                "timestamp": "2026-12-31T12:00:00Z"
            }]}
        }"#;
        let ch = parse_meta_ig(ig).unwrap();
        assert_eq!(ch.handle, "@aimbar.app");
        assert_eq!(ch.followers, 1_950);
        assert_eq!(ch.recent[0].title, "Launch reel");
        assert_eq!(ch.recent[0].views, 4_500);
    }

    #[test]
    fn parses_meta_accounts_fb_videos_and_ig_insights() {
        let accounts = r#"{
            "data": [{
                "id": "555",
                "name": "Creator Page",
                "access_token": "EAA_PAGE",
                "followers_count": 1500,
                "instagram_business_account": {"id": "777"}
            }]
        }"#;
        let (pid, fb, ig_id, ptok) = parse_meta_accounts(accounts).unwrap();
        assert_eq!(pid, "555");
        assert_eq!(fb.handle, "Creator Page");
        assert_eq!(fb.followers, 1_500);
        assert_eq!(ig_id.as_deref(), Some("777"));
        assert_eq!(ptok.as_deref(), Some("EAA_PAGE"));

        let connected_only = r#"{"data":[{"id":"111","name":"Plain Page"},{"id":"222","name":"IG Page","connected_instagram_account":{"id":"999"}}]}"#;
        let (pid2, _, ig2, _) = parse_meta_accounts(connected_only).unwrap();
        assert_eq!(pid2, "222");
        assert_eq!(ig2.as_deref(), Some("999"));

        assert_eq!(
            clean_api_error(r#"HTTP 400: {"error":{"message":"(#100) Tried accessing nonexisting field (followers_count) on node type (User)"}}"#),
            "(#100) Tried accessing nonexisting field (followers_count) on node type (User)"
        );
        assert_eq!(
            clean_api_error(r#"HTTP 401: {"data":{},"error":{"code":"scope_not_authorized","message":"The user did not authorize the scope"}}"#),
            "scope_not_authorized: The user did not authorize the scope"
        );

        let fb_vids = r#"{
            "data": [{
                "id": "v1",
                "description": "First reel line\nSecond line",
                "permalink_url": "/555/videos/v1/",
                "picture": "https://scontent.example.com/v1.jpg",
                "views": 12400,
                "created_time": "2027-01-01T10:00:00+0000",
                "likes": {"summary": {"total_count": 320}},
                "comments": {"summary": {"total_count": 24}}
            }]
        }"#;
        let list = parse_meta_fb_videos(fb_vids);
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "First reel line");
        assert_eq!(list[0].url, "https://www.facebook.com/555/videos/v1/");
        assert_eq!(list[0].views, 12_400);
        assert_eq!(list[0].likes, 320);
        assert_eq!(list[0].comments, 24);

        let ig_with_insights = r#"{
            "username": "aimbar.app",
            "followers_count": 1950,
            "media_count": 12,
            "media": {"data": [{
                "id": "m2",
                "caption": "Insight reel",
                "permalink": "https://www.instagram.com/reel/m2/",
                "like_count": 90,
                "comments_count": 7,
                "timestamp": "2027-01-01T11:00:00Z",
                "insights": {"data": [{"name": "views", "values": [{"value": 8800}]}]}
            }]}
        }"#;
        let ch = parse_meta_ig(ig_with_insights).unwrap();
        assert_eq!(ch.recent[0].views, 8_800);
        assert_eq!(ch.total_views, 8_800);
    }
}

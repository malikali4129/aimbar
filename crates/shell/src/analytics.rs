//! Background fetcher, local cache, thumbnail store, and TikTok Sandbox 1-click OAuth (hex SHA-256 PKCE).
use smooth_core::analytics::{
    clean_api_error, parse_meta_accounts, parse_meta_fb_videos, parse_meta_ig, parse_meta_ig_insight_views, parse_meta_page, parse_tiktok_token, parse_tiktok_user, parse_tiktok_videos,
    parse_youtube_channel, parse_youtube_playlist_ids, parse_youtube_videos, youtube_channel_query, ChannelStats, Platform, Snapshot, TikTokTokens,
};
use smooth_core::config::AnalyticsCfg;
use smooth_core::search::encode;
use smooth_platform as os;
use smooth_platform::util;
use std::io::{Read, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const REDIRECT_ADDR: &str = "127.0.0.1:48291";
const REDIRECT_URI: &str = "http://127.0.0.1:48291/tiktok/callback";
const THUMB_LIMIT: usize = 512 * 1024;

fn tokens_file() -> PathBuf {
    util::data_dir().join("analytics-tokens.json")
}

fn cache_file() -> PathBuf {
    util::data_dir().join("analytics-cache.json")
}

fn thumb_dir() -> PathBuf {
    util::data_dir().join("cache").join("analytics")
}

fn now_unix() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

pub fn load_tokens() -> Option<TikTokTokens> {
    let text = std::fs::read_to_string(tokens_file()).ok()?;
    let t: TikTokTokens = serde_json::from_str(&text).ok()?;
    (!t.access_token.is_empty()).then_some(t)
}

pub fn save_tokens(t: &TikTokTokens) -> Result<(), String> {
    let dir = util::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let data = serde_json::to_string_pretty(t).map_err(|e| e.to_string())?;
    std::fs::write(tokens_file(), data).map_err(|e| e.to_string())
}

pub fn clear_tokens() {
    let _ = std::fs::remove_file(tokens_file());
}

pub fn has_tiktok_tokens() -> bool {
    load_tokens().is_some()
}

pub fn load_cache() -> Snapshot {
    std::fs::read_to_string(cache_file()).ok().and_then(|s| serde_json::from_str(&s).ok()).unwrap_or_default()
}

pub fn save_cache(snap: &Snapshot) {
    let dir = util::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(data) = serde_json::to_string(snap) {
        let _ = std::fs::write(cache_file(), data);
    }
}

fn cache_thumb(url: &str) -> Option<String> {
    if !url.starts_with("https://") {
        return None;
    }
    let dir = thumb_dir();
    let hash = util::sha256(url.as_bytes());
    if hash.is_empty() {
        return None;
    }
    let path = dir.join(format!("{hash}.img"));
    if std::fs::metadata(&path).is_ok_and(|m| m.len() > 0) {
        return Some(path.to_string_lossy().into_owned());
    }
    let bytes = os::web::fetch_bytes(url, THUMB_LIMIT).ok()?;
    if bytes.is_empty() {
        return None;
    }
    let _ = std::fs::create_dir_all(&dir);
    if std::fs::write(&path, bytes).is_ok() {
        Some(path.to_string_lossy().into_owned())
    } else {
        None
    }
}

fn short_err(msg: String) -> String {
    let clean = clean_api_error(&msg);
    if clean.chars().count() > 140 {
        format!("{}…", clean.chars().take(139).collect::<String>())
    } else {
        clean
    }
}

fn error_channel(platform: Platform, handle: &str, err: String) -> ChannelStats {
    ChannelStats {
        platform,
        handle: handle.to_string(),
        url: platform.studio_url().into(),
        avatar: None,
        avatar_file: None,
        followers: 0,
        total_views: 0,
        total_likes: 0,
        video_count: 0,
        recent: vec![],
        error: Some(short_err(err)),
        updated_at: now_unix(),
    }
}

fn fetch_youtube(cfg: &AnalyticsCfg) -> Option<ChannelStats> {
    let key = cfg.youtube_key.trim();
    let channel = cfg.youtube_channel.trim();
    if key.is_empty() || channel.is_empty() {
        return None;
    }
    let (param, value) = youtube_channel_query(channel);
    let url = format!("https://www.googleapis.com/youtube/v3/channels?part=snippet,statistics,contentDetails&{param}={}&key={}", encode(&value), encode(key));
    let body = match os::web::get(&url) {
        Ok(b) => b,
        Err(e) => return Some(error_channel(Platform::YouTube, channel, e.message())),
    };
    let Some((mut ch, uploads)) = parse_youtube_channel(&body) else {
        return Some(error_channel(Platform::YouTube, channel, "Channel not found".into()));
    };
    ch.updated_at = now_unix();
    if let Some(u) = ch.avatar.as_deref() {
        ch.avatar_file = cache_thumb(u);
    }
    if !uploads.is_empty() {
        let pl_url = format!("https://www.googleapis.com/youtube/v3/playlistItems?part=contentDetails&playlistId={}&maxResults=6&key={}", encode(&uploads), encode(key));
        if let Ok(pl_body) = os::web::get(&pl_url) {
            let ids = parse_youtube_playlist_ids(&pl_body);
            if !ids.is_empty() {
                let v_url = format!("https://www.googleapis.com/youtube/v3/videos?part=snippet,statistics&id={}&key={}", encode(&ids.join(",")), encode(key));
                if let Ok(v_body) = os::web::get(&v_url) {
                    let mut videos = parse_youtube_videos(&v_body);
                    for p in &mut videos {
                        if let Some(u) = p.thumb.as_deref() {
                            p.thumb_file = cache_thumb(u);
                        }
                    }
                    ch.recent = videos;
                }
            }
        }
    }
    Some(ch)
}

fn refresh_tiktok_token(cfg: &AnalyticsCfg, tok: &TikTokTokens) -> Result<TikTokTokens, String> {
    let key = cfg.tiktok_client_key.trim();
    let secret = cfg.tiktok_client_secret.trim();
    if key.is_empty() || secret.is_empty() || tok.refresh_token.is_empty() {
        return Err("Reconnect TikTok in Settings".into());
    }
    let body = format!("client_key={}&client_secret={}&grant_type=refresh_token&refresh_token={}", encode(key), encode(secret), encode(&tok.refresh_token));
    let resp = os::web::post("https://open.tiktokapis.com/v2/oauth/token/", &[("Content-Type", "application/x-www-form-urlencoded")], body.as_bytes()).map_err(|e| e.message())?;
    let Some((access, refresh, expires_in)) = parse_tiktok_token(&resp) else {
        return Err("Invalid token refresh response".into());
    };
    let next = TikTokTokens { access_token: access, refresh_token: if refresh.is_empty() { tok.refresh_token.clone() } else { refresh }, expires_at: now_unix() + expires_in };
    save_tokens(&next)?;
    Ok(next)
}

fn fetch_tiktok(cfg: &AnalyticsCfg) -> Option<ChannelStats> {
    let mut tok = load_tokens()?;
    let now = now_unix();
    if tok.expires_at > 0 && tok.expires_at <= now + 300 {
        match refresh_tiktok_token(cfg, &tok) {
            Ok(fresh) => tok = fresh,
            Err(e) => return Some(error_channel(Platform::TikTok, "TikTok", e)),
        }
    }
    let auth = format!("Bearer {}", tok.access_token);
    let user_url = "https://open.tiktokapis.com/v2/user/info/?fields=open_id,display_name,avatar_url,follower_count,following_count,likes_count,video_count";
    let user_body = match os::web::get_headers(user_url, &[("Authorization", &auth)]) {
        Ok(b) => b,
        Err(e) => return Some(error_channel(Platform::TikTok, "TikTok", e.message())),
    };
    let mut ch = parse_tiktok_user(&user_body).unwrap_or_else(|| error_channel(Platform::TikTok, "TikTok", "Could not read TikTok profile".into()));
    ch.updated_at = now_unix();
    if let Some(u) = ch.avatar.as_deref() {
        ch.avatar_file = cache_thumb(u);
    }

    let vids_url = "https://open.tiktokapis.com/v2/video/list/?fields=id,title,video_description,cover_image_url,share_url,view_count,like_count,comment_count,share_count,create_time";
    let payload = br#"{"max_count":6}"#;
    if let Ok(v_body) = os::web::post(vids_url, &[("Authorization", &auth), ("Content-Type", "application/json")], payload) {
        let mut videos = parse_tiktok_videos(&v_body);
        for p in &mut videos {
            if let Some(u) = p.thumb.as_deref() {
                p.thumb_file = cache_thumb(u);
            }
        }
        ch.total_views = videos.iter().map(|v| v.views).sum();
        ch.recent = videos;
    }
    Some(ch)
}

fn fetch_meta(cfg: &AnalyticsCfg) -> Vec<ChannelStats> {
    let token = cfg.meta_token.trim();
    if token.is_empty() {
        return vec![];
    }
    let page_target = cfg.meta_page_id.trim();
    let mut page_token = token.to_string();
    let (page_id, mut fb, ig_id) = if page_target.is_empty() {
        // Call /me/accounts WITHOUT followers_count first (User tokens return Pages here,
        // and Page Access Tokens return an error on /me/accounts so we safely fall back to /me).
        let accounts_url = format!("https://graph.facebook.com/v21.0/me/accounts?fields=id,name,access_token,instagram_business_account,connected_instagram_account&access_token={}", encode(token));
        match os::web::get(&accounts_url) {
            Ok(acc_body) => {
                let Some((pid, fb_base, ig_base, ptok)) = parse_meta_accounts(&acc_body) else {
                    return vec![error_channel(
                        Platform::Facebook,
                        "Facebook Page",
                        "No Page on this token — in Graph API Explorer choose your Page under 'User or Page' (with pages_show_list)".into(),
                    )];
                };
                if let Some(pt) = ptok {
                    page_token = pt;
                }
                let detail_url = format!(
                    "https://graph.facebook.com/v21.0/{}?fields=id,name,followers_count,fan_count,picture.type(large){{url}},instagram_business_account,connected_instagram_account&access_token={}",
                    encode(&pid),
                    encode(&page_token)
                );
                if let Ok(detail_body) = os::web::get(&detail_url) {
                    if let Some((fb_full, ig_full)) = parse_meta_page(&detail_body) {
                        (pid, fb_full, ig_full.or(ig_base))
                    } else {
                        (pid, fb_base, ig_base)
                    }
                } else {
                    (pid, fb_base, ig_base)
                }
            }
            Err(_) => {
                // Direct Page Access Token: /me is the Page node itself.
                let me_url = format!(
                    "https://graph.facebook.com/v21.0/me?fields=id,name,followers_count,fan_count,picture.type(large){{url}},instagram_business_account,connected_instagram_account&access_token={}",
                    encode(token)
                );
                match os::web::get(&me_url) {
                    Ok(body) => match parse_meta_page(&body) {
                        Some((ch, ig)) => {
                            let pid = ch.url.rsplit('/').next().unwrap_or("").to_string();
                            (pid, ch, ig)
                        }
                        None => return vec![error_channel(Platform::Facebook, "Facebook Page", "Could not read Facebook Page".into())],
                    },
                    Err(e) => return vec![error_channel(Platform::Facebook, "Facebook Page", e.message())],
                }
            }
        }
    } else {
        // If caller passed a User token along with a specific Page ID, try upgrading to its Page token.
        let accounts_url = format!("https://graph.facebook.com/v21.0/me/accounts?fields=id,access_token&access_token={}", encode(token));
        if let Ok(acc_body) = os::web::get(&accounts_url) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&acc_body) {
                if let Some(pt) = v["data"].as_array().and_then(|arr| arr.iter().find(|p| p["id"].as_str() == Some(page_target))).and_then(|p| p["access_token"].as_str()).filter(|s| !s.is_empty()) {
                    page_token = pt.to_string();
                }
            }
        }
        let page_url = format!(
            "https://graph.facebook.com/v21.0/{}?fields=id,name,followers_count,fan_count,picture.type(large){{url}},instagram_business_account,connected_instagram_account&access_token={}",
            encode(page_target),
            encode(&page_token)
        );
        match os::web::get(&page_url) {
            Ok(body) => match parse_meta_page(&body) {
                Some((ch, ig)) => (page_target.to_string(), ch, ig),
                None => return vec![error_channel(Platform::Facebook, "Facebook Page", "Could not read Facebook Page".into())],
            },
            Err(e) => return vec![error_channel(Platform::Facebook, "Facebook Page", e.message())],
        }
    };

    fb.updated_at = now_unix();
    if let Some(u) = fb.avatar.as_deref() {
        fb.avatar_file = cache_thumb(u);
    }
    if !page_id.is_empty() && page_id.chars().all(|c| c.is_ascii_digit()) {
        let vids_url = format!(
            "https://graph.facebook.com/v21.0/{}/videos?fields=id,title,description,permalink_url,picture,views,created_time,likes.summary(true),comments.summary(true)&limit=6&access_token={}",
            encode(&page_id),
            encode(&page_token)
        );
        let reels_url = format!(
            "https://graph.facebook.com/v21.0/{}/video_reels?fields=id,description,permalink_url,picture,views,created_time,likes.summary(true),comments.summary(true)&limit=6&access_token={}",
            encode(&page_id),
            encode(&page_token)
        );
        let mut videos = os::web::get(&vids_url).map(|b| parse_meta_fb_videos(&b)).unwrap_or_default();
        if videos.is_empty() {
            videos = os::web::get(&reels_url).map(|b| parse_meta_fb_videos(&b)).unwrap_or_default();
        }
        for p in &mut videos {
            if let Some(u) = p.thumb.as_deref() {
                p.thumb_file = cache_thumb(u);
            }
        }
        fb.total_views = videos.iter().map(|v| v.views).sum();
        fb.total_likes = videos.iter().map(|v| v.likes).sum();
        fb.recent = videos;
    }

    let mut out = vec![fb];
    if let Some(ig) = ig_id {
        let ig_with_insights = format!(
            "https://graph.facebook.com/v21.0/{}?fields=username,name,profile_picture_url,followers_count,media_count,media.limit(6){{id,caption,permalink,media_url,thumbnail_url,like_count,comments_count,timestamp,insights.metric(views)}}&access_token={}",
            encode(&ig),
            encode(&page_token)
        );
        let ig_basic = format!(
            "https://graph.facebook.com/v21.0/{}?fields=username,name,profile_picture_url,followers_count,media_count,media.limit(6){{id,caption,permalink,media_url,thumbnail_url,like_count,comments_count,timestamp}}&access_token={}",
            encode(&ig),
            encode(&page_token)
        );
        let res = match os::web::get(&ig_with_insights) {
            Ok(b) => Ok((b, false)),
            Err(_) => os::web::get(&ig_basic).map(|b| (b, true)),
        };
        match res {
            Ok((ig_body, need_per_post_insights)) => {
                if let Some(mut ig_ch) = parse_meta_ig(&ig_body) {
                    ig_ch.updated_at = now_unix();
                    if let Some(u) = ig_ch.avatar.as_deref() {
                        ig_ch.avatar_file = cache_thumb(u);
                    }
                    for p in &mut ig_ch.recent {
                        if need_per_post_insights && p.views == 0 {
                            let ins_url = format!("https://graph.facebook.com/v21.0/{}/insights?metric=views&access_token={}", encode(&p.id), encode(&page_token));
                            if let Ok(ins_body) = os::web::get(&ins_url) {
                                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&ins_body) {
                                    p.views = parse_meta_ig_insight_views(&v);
                                }
                            }
                        }
                        if let Some(u) = p.thumb.as_deref() {
                            p.thumb_file = cache_thumb(u);
                        }
                    }
                    ig_ch.total_views = ig_ch.recent.iter().map(|p| p.views).sum();
                    out.push(ig_ch);
                }
            }
            Err(e) => out.push(error_channel(Platform::Instagram, "Instagram", e.message())),
        }
    }
    out
}

pub fn fetch_all(cfg: &AnalyticsCfg) -> Snapshot {
    let mut channels = Vec::new();
    if let Some(yt) = fetch_youtube(cfg) {
        channels.push(yt);
    }
    if let Some(tt) = fetch_tiktok(cfg) {
        channels.push(tt);
    }
    channels.extend(fetch_meta(cfg));
    let snap = Snapshot { channels };
    save_cache(&snap);
    snap
}

fn random_chars(len: usize) -> String {
    const SET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-._~";
    let mut out = String::with_capacity(len);
    let mut seed = util::sha256(format!("{:?}-{}-{}", SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos(), std::process::id(), util::idle_seconds()).as_bytes());
    while out.len() < len {
        let bytes = seed.as_bytes();
        for (i, b) in bytes.iter().enumerate() {
            if out.len() >= len {
                break;
            }
            let idx = (*b as usize + i * 7) % SET.len();
            out.push(SET[idx] as char);
        }
        seed = util::sha256(format!("{seed}-{}-{}", out.len(), std::process::id()).as_bytes());
    }
    out
}

fn url_decode(s: &str) -> String {
    let mut out = Vec::with_capacity(s.len());
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let Ok(val) = u8::from_str_radix(&s[i + 1..i + 3], 16) {
                out.push(val);
                i += 3;
                continue;
            }
        }
        out.push(if b[i] == b'+' { b' ' } else { b[i] });
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| url_decode(v))
    })
}

/// 1-click TikTok Sandbox Desktop OAuth using lowercase hex SHA-256 PKCE as required by TikTok.
pub fn connect_tiktok(client_key: String, client_secret: String) -> Result<(), String> {
    let key = client_key.trim();
    let secret = client_secret.trim();
    if key.is_empty() || secret.is_empty() {
        return Err("Enter your TikTok Client Key and Client Secret first".into());
    }
    let verifier = random_chars(64);
    // TikTok Desktop Login Kit requires lowercase HEX SHA-256 (NOT base64url).
    let challenge = util::sha256(verifier.as_bytes());
    let state = random_chars(24);
    let listener = TcpListener::bind(REDIRECT_ADDR).map_err(|e| format!("Could not listen on {REDIRECT_ADDR}: {e}"))?;
    let _ = listener.set_nonblocking(true);

    let auth_url = format!(
        "https://www.tiktok.com/v2/auth/authorize/?client_key={}&scope=user.info.basic,user.info.stats,video.list&response_type=code&redirect_uri={}&state={}&code_challenge={}&code_challenge_method=S256",
        encode(key),
        encode(REDIRECT_URI),
        encode(&state),
        encode(&challenge)
    );
    util::open(&auth_url);

    let deadline = Instant::now() + Duration::from_secs(120);
    let (code, got_state) = loop {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                let mut buf = [0u8; 4096];
                let n = stream.read(&mut buf).unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req.lines().next().and_then(|l| l.split_whitespace().nth(1)).unwrap_or("");
                let Some(query) = path.split_once('?').map(|x| x.1) else {
                    let _ = stream.write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                };
                if let Some(err) = query_param(query, "error_description").or_else(|| query_param(query, "error")) {
                    let html = format!(
                        "<!doctype html><html><body style='font-family:sans-serif;background:#111;color:#fff;padding:40px;text-align:center'><h2>TikTok connection cancelled</h2><p>{err}</p></body></html>"
                    );
                    let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len()).as_bytes());
                    return Err(err);
                }
                let Some(c) = query_param(query, "code") else {
                    let _ = stream.write_all(b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                    continue;
                };
                let st = query_param(query, "state").unwrap_or_default();
                let html = "<!doctype html><html><body style='font-family:sans-serif;background:#10141f;color:#e6edf7;padding:48px;text-align:center'><h2>Connected to Aimbar!</h2><p>You can close this browser tab and return to Aimbar.</p></body></html>";
                let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{html}", html.len()).as_bytes());
                break (c, st);
            }
            Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() >= deadline {
                    return Err("Timed out waiting for TikTok sign-in".into());
                }
                std::thread::sleep(Duration::from_millis(120));
            }
            Err(e) => return Err(format!("OAuth listener error: {e}")),
        }
    };
    drop(listener);
    if got_state != state {
        return Err("TikTok sign-in state did not match".into());
    }
    let body = format!(
        "client_key={}&client_secret={}&code={}&grant_type=authorization_code&redirect_uri={}&code_verifier={}",
        encode(key),
        encode(secret),
        encode(&code),
        encode(REDIRECT_URI),
        encode(&verifier)
    );
    let resp = os::web::post("https://open.tiktokapis.com/v2/oauth/token/", &[("Content-Type", "application/x-www-form-urlencoded")], body.as_bytes()).map_err(|e| e.message())?;
    let Some((access, refresh, expires_in)) = parse_tiktok_token(&resp) else {
        return Err(short_err(format!("Token exchange failed: {resp}")));
    };
    save_tokens(&TikTokTokens { access_token: access, refresh_token: refresh, expires_at: now_unix() + expires_in })
}

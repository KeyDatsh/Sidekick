//! The library: useful things the user keeps (repositories, tools, articles, videos), each with a
//! category and tags to find it by. The assistant fills it: it reads a source the user points at (a
//! public Telegram channel, a GitHub repository, a YouTube video, any web page) and files what is worth
//! keeping. The deck's Library module shows it, with search and filters.
//!
//! Sources are read here, not by Claude's web fetch, which only opens links already in the conversation:
//! - Telegram: the public web view of a channel, `t.me/s/<name>`, its latest posts or older ones.
//! - GitHub: the REST API without sign-in (60 requests an hour), the repository and its README.
//! - YouTube: the watch page, its title, channel and description.
//! - Anything else: the page's text and its links.

use std::time::Duration;

use serde_json::{json, Value};
use tauri::{AppHandle, Emitter, Manager};

use crate::{agent::tool, db::LibraryItem, App};

pub const KINDS: [&str; 6] = ["repo", "tool", "article", "video", "post", "other"];
const AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Sidekick desktop assistant";
/// How much of a page or a README goes to Claude.
const TEXT_MAX: usize = 12_000;
const README_MAX: usize = 6_000;

pub fn tools() -> Vec<Value> {
    let nullable = |t: &str| json!({ "type": [t, "null"] });
    vec![
        tool("read_source", "Reads what is behind a link, to look at it or file it in the library: a public \
              Telegram channel (its latest posts; `before`: a post number, for the posts before it), a GitHub \
              repository (description, stars, language, topics, README), a YouTube video (title, channel, \
              description) or any web page (its text and the links in it). Use it, not web_fetch, for these.",
            json!({
                "source": { "type": "string", "description": "A link, or a Telegram channel as @name" },
                "before": nullable("integer"),
            }), &["source", "before"]),
        tool("library_overview", "The library's categories and tags, with how many entries each has. Look at \
              it before saving, to reuse the categories and tags already there.", json!({}), &[]),
        tool("save_to_library", "Keeps something useful in the user's library: a repository, tool, article, \
              video or post. Saving a link already kept updates it. Read the source first (read_source) and \
              look at library_overview, to reuse its categories and tags.",
            json!({
                "url": { "type": "string", "description": "The link to the thing itself (for a tool found in a post: the tool's own link)" },
                "title": { "type": "string", "description": "Its name, short" },
                "summary": { "type": "string", "description": "In English, one to three sentences: what it is and what it is good for" },
                "kind": { "type": "string", "enum": KINDS },
                "category": { "type": "string", "description": "One broad area in Title Case (such as AI agents, Dev tools, UI, \
                    Self-hosting, Learning); an existing one when it fits" },
                "tags": { "type": "array", "items": { "type": "string" }, "description": "Two to six short lowercase tags: \
                    language, framework, what it does" },
                "source": { "type": "string", "description": "Where it was found (such as the channel @name or an article's title), or empty" },
                "meta": { "type": "string", "description": "Short facts, such as \"★ 12.3k · Rust\" for a repository or the \
                    channel for a video; empty if none" },
            }), &["url", "title", "summary", "kind", "category", "tags", "source", "meta"]),
        tool("search_library", "Entries of the library whose title, summary, tags or link contain all the \
              words (an empty query: all), optionally only of one category or with one tag; newest first.",
            json!({
                "query": { "type": "string" },
                "category": nullable("string"),
                "tag": nullable("string"),
            }), &["query", "category", "tag"]),
        tool("update_library_item", "Changes an entry of the library; null leaves a field as it is.",
            json!({
                "id": { "type": "integer" },
                "title": nullable("string"),
                "summary": nullable("string"),
                "kind": { "type": ["string", "null"], "description": "repo, tool, article, video, post or other" },
                "category": nullable("string"),
                "tags": { "type": ["array", "null"], "items": { "type": "string" } },
            }), &["id", "title", "summary", "kind", "category", "tags"]),
        tool("delete_library_item", "Removes an entry from the library. Only when the user asks.",
            json!({ "id": { "type": "integer" } }), &["id"]),
    ]
}

pub fn run(handle: &AppHandle, name: &str, input: &Value) -> Option<(String, Result<Value, String>)> {
    let state = handle.state::<App>();
    let app: &App = &state;
    let err = |e: rusqlite::Error| e.to_string();
    let text = |key: &str| input[key].as_str().unwrap_or_default().trim().to_owned();
    let done = match name {
        "read_source" => {
            let source = text("source");
            let result = read(&source, input["before"].as_i64());
            (format!("Read {}", short(&source)), result)
        }
        "library_overview" => {
            let items = app.db().library().unwrap_or_default();
            ("Looked at the library".into(), Ok(overview(&items)))
        }
        "save_to_library" => {
            let item = LibraryItem {
                url: clean_url(&text("url")),
                title: text("title"),
                summary: text("summary"),
                kind: kind(&text("kind")),
                category: text("category"),
                tags: tags(&input["tags"]),
                source: text("source"),
                meta: text("meta"),
                ..LibraryItem::default()
            };
            let result = if !item.url.starts_with("http://") && !item.url.starts_with("https://") {
                Err("The url must be a web link".to_owned())
            } else if item.title.is_empty() {
                Err("The title is empty".to_owned())
            } else {
                app.db().save_library(&item).map_err(err).map(|(id, new)| json!({ "id": id, "updated": !new }))
            };
            let _ = handle.emit("changed", ());
            (format!("Saved to the library: {}", item.title), result)
        }
        "search_library" => {
            let items = app.db().library().unwrap_or_default();
            let found = search(&items, &text("query"), input["category"].as_str(), input["tag"].as_str());
            let total = found.len();
            let shown: Vec<Value> = found.into_iter().take(30).map(item_json).collect();
            ("Searched the library".into(), Ok(json!({ "found": total, "items": shown })))
        }
        "update_library_item" => {
            let id = input["id"].as_i64().unwrap_or_default();
            let result = (|| {
                let mut it = app.db().library_item(id).map_err(err)?.ok_or("No such entry")?;
                if let Some(v) = input["title"].as_str() { it.title = v.trim().to_owned(); }
                if let Some(v) = input["summary"].as_str() { it.summary = v.trim().to_owned(); }
                if let Some(v) = input["kind"].as_str() { it.kind = kind(v); }
                if let Some(v) = input["category"].as_str() { it.category = v.trim().to_owned(); }
                if input["tags"].is_array() { it.tags = tags(&input["tags"]); }
                app.db().update_library(&it).map_err(err)?;
                Ok(json!("ok"))
            })();
            let _ = handle.emit("changed", ());
            ("Changed a library entry".into(), result)
        }
        "delete_library_item" => {
            let id = input["id"].as_i64().unwrap_or_default();
            let result = app.db().delete_library(id).map_err(err)
                .and_then(|found| if found { Ok(json!("ok")) } else { Err("No such entry".into()) });
            let _ = handle.emit("changed", ());
            ("Removed a library entry".into(), result)
        }
        _ => return None,
    };
    Some(done)
}

fn short(s: &str) -> String {
    let s = s.trim_start_matches("https://").trim_start_matches("http://").trim_start_matches("www.");
    if s.chars().count() > 60 { format!("{}…", s.chars().take(60).collect::<String>()) } else { s.to_owned() }
}

fn kind(k: &str) -> String {
    let k = k.trim().to_lowercase();
    if KINDS.contains(&k.as_str()) { k } else { "other".into() }
}

/// Lowercase, without #, words joined by -, each once, at most eight.
fn tags(v: &Value) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for t in v.as_array().into_iter().flatten().filter_map(Value::as_str) {
        let t = t.trim().trim_start_matches('#').to_lowercase().split_whitespace().collect::<Vec<_>>().join("-").replace(',', "");
        if !t.is_empty() && !out.contains(&t) && out.len() < 8 {
            out.push(t);
        }
    }
    out
}

fn clean_url(u: &str) -> String {
    u.trim().trim_end_matches('/').to_owned()
}

fn item_json(it: &LibraryItem) -> Value {
    json!({
        "id": it.id, "url": it.url, "title": it.title, "summary": it.summary, "kind": it.kind,
        "category": it.category, "tags": it.tags, "source": it.source, "meta": it.meta, "added": it.added,
    })
}

fn search<'a>(items: &'a [LibraryItem], query: &str, category: Option<&str>, tag: Option<&str>) -> Vec<&'a LibraryItem> {
    let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
    let category = category.map(|c| c.trim().to_lowercase()).filter(|c| !c.is_empty());
    let tag = tag.map(|t| t.trim().trim_start_matches('#').to_lowercase()).filter(|t| !t.is_empty());
    items
        .iter()
        .filter(|it| category.as_ref().is_none_or(|c| it.category.to_lowercase() == *c))
        .filter(|it| tag.as_ref().is_none_or(|t| it.tags.iter().any(|x| x == t)))
        .filter(|it| {
            let hay = format!("{} {} {} {} {} {}", it.title, it.summary, it.tags.join(" "), it.url, it.category, it.source).to_lowercase();
            words.iter().all(|w| hay.contains(w.as_str()))
        })
        .collect()
}

fn overview(items: &[LibraryItem]) -> Value {
    let mut categories: Vec<(String, usize)> = vec![];
    let mut tag_counts: Vec<(String, usize)> = vec![];
    let count = |list: &mut Vec<(String, usize)>, key: &str| match list.iter_mut().find(|(k, _)| k == key) {
        Some((_, n)) => *n += 1,
        None => list.push((key.to_owned(), 1)),
    };
    for it in items {
        if !it.category.is_empty() {
            count(&mut categories, &it.category);
        }
        for t in &it.tags {
            count(&mut tag_counts, t);
        }
    }
    categories.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    tag_counts.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
    json!({
        "entries": items.len(),
        "categories": categories.iter().map(|(k, n)| json!({ "name": k, "entries": n })).collect::<Vec<_>>(),
        "tags": tag_counts.iter().take(80).map(|(k, n)| json!({ "name": k, "entries": n })).collect::<Vec<_>>(),
    })
}

// Reading sources

enum Source {
    Telegram { channel: String },
    GitHub { owner: String, repo: String },
    YouTube(String),
    Page(String),
}

fn classify(source: &str) -> Result<Source, String> {
    let s = source.trim();
    if let Some(name) = s.strip_prefix('@') {
        return Ok(Source::Telegram { channel: name.to_owned() });
    }
    let url = if s.starts_with("http://") || s.starts_with("https://") { s.to_owned() } else { format!("https://{s}") };
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(&url);
    let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
    let host = host.trim_start_matches("www.").to_lowercase();
    let parts: Vec<&str> = path.split(['?', '#']).next().unwrap_or("").split('/').filter(|p| !p.is_empty()).collect();
    match host.as_str() {
        "t.me" | "telegram.me" => {
            let parts: Vec<&str> = parts.into_iter().filter(|p| *p != "s").collect();
            match parts.first() {
                Some(name) if !name.starts_with('+') && *name != "joinchat" => Ok(Source::Telegram { channel: (*name).to_owned() }),
                _ => Err("Only public channels can be read (a link like t.me/name)".into()),
            }
        }
        "github.com" if parts.len() >= 2 && !["orgs", "topics", "features", "marketplace", "collections", "sponsors"].contains(&parts[0]) => {
            Ok(Source::GitHub { owner: parts[0].to_owned(), repo: parts[1].trim_end_matches(".git").to_owned() })
        }
        "youtube.com" | "m.youtube.com" | "youtu.be" => Ok(Source::YouTube(url)),
        _ if host.contains('.') => Ok(Source::Page(url)),
        _ => Err("Not a link".into()),
    }
}

fn read(source: &str, before: Option<i64>) -> Result<Value, String> {
    match classify(source)? {
        Source::Telegram { channel } => telegram(&channel, before),
        Source::GitHub { owner, repo } => github(&owner, &repo).or_else(|_| page(&format!("https://github.com/{owner}/{repo}"))),
        Source::YouTube(url) => youtube(&url),
        Source::Page(url) => page(&url),
    }
}

fn fetch(url: &str, accept: &str) -> Result<String, String> {
    let mut resp = ureq::get(url)
        .header("user-agent", AGENT)
        .header("accept", accept)
        .header("accept-language", "en,uk;q=0.8")
        .header("cookie", "CONSENT=YES+1")
        .config()
        .http_status_as_error(false)
        .timeout_global(Some(Duration::from_secs(20)))
        .build()
        .call()
        .map_err(|e| format!("Cannot open {}: {e}", short(url)))?;
    let status = resp.status().as_u16();
    let body = resp.body_mut().with_config().limit(8 << 20).read_to_string().map_err(|e| e.to_string())?;
    match status {
        200 => Ok(body),
        404 => Err(format!("{} was not found", short(url))),
        403 | 429 => Err(format!("{} refused (status {status}); try again later", short(url))),
        _ => Err(format!("{} answered with status {status}", short(url))),
    }
}

fn telegram(channel: &str, before: Option<i64>) -> Result<Value, String> {
    let url = match before {
        Some(n) => format!("https://t.me/s/{channel}?before={n}"),
        None => format!("https://t.me/s/{channel}"),
    };
    let html = fetch(&url, "text/html")?;
    let mut posts = vec![];
    for part in html.split("class=\"tgme_widget_message_wrap").skip(1) {
        let post = attr(part, "data-post").unwrap_or_default();
        let number: Option<i64> = post.rsplit('/').next().and_then(|n| n.parse().ok());
        let text = part.find("tgme_widget_message_text").map(|i| strip_html(inner(part, i))).unwrap_or_default();
        let date = part.find("<time").and_then(|i| attr(&part[i..], "datetime")).unwrap_or_default();
        let links: Vec<String> = links(part, "https://t.me").into_iter().filter(|l| !l.contains("//t.me/")).take(15).collect();
        if text.is_empty() && links.is_empty() {
            continue;
        }
        posts.push(json!({
            "post": number, "link": format!("https://t.me/{post}"), "date": date,
            "text": cut(&text, 1500), "links": links,
        }));
    }
    if posts.is_empty() {
        return Err(format!("No public posts in @{channel}: the channel may be private or the name wrong"));
    }
    let oldest = posts.iter().filter_map(|p| p["post"].as_i64()).min();
    Ok(json!({
        "channel": format!("@{channel}"),
        "title": meta(&html, "og:title"),
        "about": meta(&html, "og:description"),
        "posts": posts,
        "older": oldest.map(|n| format!("read_source with before = {n} gives the posts before these")),
    }))
}

fn github(owner: &str, repo: &str) -> Result<Value, String> {
    let api = format!("https://api.github.com/repos/{owner}/{repo}");
    let r: Value = serde_json::from_str(&fetch(&api, "application/vnd.github+json")?).map_err(|e| e.to_string())?;
    let readme = fetch(&format!("{api}/readme"), "application/vnd.github.raw").unwrap_or_default();
    let stars = r["stargazers_count"].as_i64().unwrap_or_default();
    Ok(json!({
        "url": r["html_url"], "name": r["full_name"], "description": r["description"],
        "stars": stars, "stars_short": stars_short(stars), "language": r["language"], "topics": r["topics"],
        "homepage": r["homepage"], "license": r["license"]["spdx_id"], "last_push": r["pushed_at"],
        "archived": r["archived"], "fork": r["fork"],
        "readme": cut(&readme, README_MAX),
    }))
}

fn stars_short(n: i64) -> String {
    if n >= 1000 { format!("★ {:.1}k", n as f64 / 1000.0) } else { format!("★ {n}") }
}

fn youtube(url: &str) -> Result<Value, String> {
    let html = fetch(url, "text/html")?;
    let description = json_string_after(&html, "\"shortDescription\":\"").unwrap_or_else(|| meta(&html, "og:description"));
    Ok(json!({
        "url": url,
        "title": meta(&html, "og:title"),
        "channel": json_string_after(&html, "\"ownerChannelName\":\"").or_else(|| json_string_after(&html, "\"author\":\"")),
        "seconds": json_string_after(&html, "\"lengthSeconds\":\""),
        "description": cut(&description, TEXT_MAX / 2),
        "links": links_in_text(&description),
    }))
}

fn page(url: &str) -> Result<Value, String> {
    let html = fetch(url, "text/html,application/xhtml+xml")?;
    let title = between(&html, "<title", "</title>").map(|t| strip_html(t.split_once('>').map(|(_, t)| t).unwrap_or(t))).unwrap_or_default();
    let body = between(&html, "<body", "</body>").unwrap_or(&html);
    let mut found = links(body, &origin(url));
    // Repositories first: they are what the library mostly keeps.
    found.sort_by_key(|l| !l.contains("github.com/"));
    Ok(json!({
        "url": url,
        "title": if title.is_empty() { meta(&html, "og:title") } else { title },
        "description": meta(&html, "og:description"),
        "text": cut(&strip_html(body), TEXT_MAX),
        "links": found.into_iter().take(60).collect::<Vec<_>>(),
    }))
}

// Small HTML helpers: enough for reading, no parser.

fn cut(s: &str, max: usize) -> String {
    if s.chars().count() <= max { s.to_owned() } else { format!("{}…", s.chars().take(max).collect::<String>()) }
}

fn origin(url: &str) -> String {
    let (scheme, rest) = url.split_once("://").unwrap_or(("https", url));
    format!("{scheme}://{}", rest.split('/').next().unwrap_or(rest))
}

fn between<'a>(s: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let lower = s.to_ascii_lowercase();
    let a = lower.find(start)?;
    let b = lower[a..].find(end).map(|b| a + b).unwrap_or(s.len());
    Some(&s[a..b])
}

/// The value of an attribute in the first tag that has it.
fn attr(s: &str, name: &str) -> Option<String> {
    let key = format!("{name}=\"");
    let i = s.find(&key)? + key.len();
    let j = s[i..].find('"')? + i;
    Some(decode(&s[i..j]))
}

/// The content of a <meta property|name="key" content="…">.
fn meta(html: &str, key: &str) -> String {
    for quote in ['"', '\''] {
        let needle = format!("{quote}{key}{quote}");
        if let Some(i) = html.find(&needle) {
            let start = html[..i].rfind('<').unwrap_or(0);
            let end = html[i..].find('>').map(|j| i + j).unwrap_or(html.len());
            if let Some(v) = attr(&html[start..end], "content") {
                return v;
            }
        }
    }
    String::new()
}

/// The inside of the element whose opening tag contains position `at`, nested divs counted.
fn inner(s: &str, at: usize) -> &str {
    let Some(open_end) = s[at..].find('>').map(|j| at + j + 1) else { return "" };
    let mut depth = 1;
    let mut i = open_end;
    while i < s.len() {
        let Some(j) = s[i..].find("div").map(|j| i + j) else { break };
        if s[..j].ends_with("</") {
            depth -= 1;
            if depth == 0 {
                return &s[open_end..j - 2];
            }
        } else if s[..j].ends_with('<') {
            depth += 1;
        }
        i = j + 3;
    }
    &s[open_end..]
}

/// Absolute http(s) links of the href attributes, each once; `base` completes those starting with /.
fn links(html: &str, base: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for part in html.split("href=\"").skip(1) {
        let Some(end) = part.find('"') else { continue };
        let raw = decode(&part[..end]);
        let link = if raw.starts_with("//") {
            format!("https:{raw}")
        } else if raw.starts_with('/') {
            format!("{base}{raw}")
        } else {
            raw
        };
        let link = link.split('#').next().unwrap_or_default().trim_end_matches('/').to_owned();
        if (link.starts_with("https://") || link.starts_with("http://")) && !out.contains(&link) {
            out.push(link);
        }
    }
    out
}

fn links_in_text(text: &str) -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for word in text.split_whitespace() {
        let w = word.trim_end_matches([')', '.', ',', ']']);
        if (w.starts_with("https://") || w.starts_with("http://")) && !out.iter().any(|o| o == w) {
            out.push(w.to_owned());
        }
    }
    out.truncate(30);
    out
}

/// A JSON string in a page's script, from just after `key` (which ends with its opening quote).
fn json_string_after(html: &str, key: &str) -> Option<String> {
    let start = html.find(key)? + key.len();
    let bytes = html.as_bytes();
    let mut i = start;
    while i < bytes.len() {
        match bytes[i] {
            b'\\' => i += 2,
            b'"' => break,
            _ => i += 1,
        }
    }
    serde_json::from_str::<String>(&format!("\"{}\"", html.get(start..i)?)).ok()
}

fn decode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(i) = rest.find('&') {
        out.push_str(&rest[..i]);
        rest = &rest[i..];
        // Within the next few characters (not bytes: the text around may be Cyrillic).
        let Some(end) = rest.char_indices().take(10).find(|&(_, c)| c == ';').map(|(j, _)| j) else {
            out.push('&');
            rest = &rest[1..];
            continue;
        };
        let entity = &rest[1..end];
        let ch = match entity {
            "amp" => Some('&'), "lt" => Some('<'), "gt" => Some('>'), "quot" => Some('"'), "apos" | "#39" => Some('\''),
            "nbsp" => Some(' '),
            e if e.starts_with("#x") || e.starts_with("#X") => u32::from_str_radix(&e[2..], 16).ok().and_then(char::from_u32),
            e if e.starts_with('#') => e[1..].parse().ok().and_then(char::from_u32),
            _ => None,
        };
        match ch {
            Some(c) => { out.push(c); rest = &rest[end + 1..]; }
            None => { out.push('&'); rest = &rest[1..]; }
        }
    }
    out.push_str(rest);
    out
}

/// The text of HTML: scripts and styles dropped, blocks on their own lines, spaces collapsed.
fn strip_html(html: &str) -> String {
    let mut s = html.to_owned();
    for tag in ["script", "style", "noscript", "svg", "template"] {
        loop {
            let lower = s.to_ascii_lowercase();
            let Some(a) = lower.find(&format!("<{tag}")) else { break };
            let end = format!("</{tag}>");
            let b = lower[a..].find(&end).map(|b| a + b + end.len()).unwrap_or(s.len());
            s.replace_range(a..b, " ");
        }
    }
    let mut text = String::with_capacity(s.len() / 2);
    let mut rest = s.as_str();
    while let Some(i) = rest.find('<') {
        text.push_str(&rest[..i]);
        let Some(j) = rest[i..].find('>') else { rest = ""; break };
        let tag = rest[i + 1..i + j].trim_start_matches('/').to_ascii_lowercase();
        let name = tag.split(|c: char| !c.is_ascii_alphanumeric()).next().unwrap_or("");
        let block = ["br", "p", "div", "li", "tr", "h1", "h2", "h3", "h4", "h5", "h6", "section", "article", "pre", "blockquote"];
        text.push(if block.contains(&name) { '\n' } else { ' ' });
        rest = &rest[i + j + 1..];
    }
    text.push_str(rest);
    let text = decode(&text);
    let mut out = String::new();
    let mut blank = false;
    for line in text.lines() {
        let line = line.split_whitespace().collect::<Vec<_>>().join(" ");
        if line.is_empty() {
            blank = !out.is_empty();
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank { "\n\n" } else { "\n" });
        }
        out.push_str(&line);
        blank = false;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sources_are_told_apart() {
        assert!(matches!(classify("@toolsdaily"), Ok(Source::Telegram { channel }) if channel == "toolsdaily"));
        assert!(matches!(classify("https://t.me/s/toolsdaily/123"), Ok(Source::Telegram { channel }) if channel == "toolsdaily"));
        assert!(classify("https://t.me/+AbCdEf").is_err());
        assert!(matches!(classify("github.com/tauri-apps/tauri/tree/dev"), Ok(Source::GitHub { owner, repo }) if owner == "tauri-apps" && repo == "tauri"));
        assert!(matches!(classify("https://youtu.be/abc"), Ok(Source::YouTube(_))));
        assert!(matches!(classify("https://example.com/post"), Ok(Source::Page(_))));
    }

    #[test]
    fn html_becomes_text_and_links() {
        let html = "<p>Hello&nbsp;<b>world</b> &amp; <a href=\"/x\">more</a></p><script>var a=1;</script><div>Next &#8212; line</div>";
        assert_eq!(strip_html(html), "Hello world & more\n\nNext — line");
        assert_eq!(links(html, "https://site.io"), vec!["https://site.io/x"]);
        assert_eq!(meta("<meta property=\"og:title\" content=\"A &amp; B\">", "og:title"), "A & B");
        assert_eq!(decode("Інструменти & сервіси &amp; ще"), "Інструменти & сервіси & ще");
        assert_eq!(json_string_after("x\"shortDescription\":\"Line\\nTwo \\\"q\\\"\",", "\"shortDescription\":\""), Some("Line\nTwo \"q\"".into()));
    }

    #[test]
    fn a_telegram_post_text_keeps_its_nested_parts() {
        let part = "<div class=\"tgme_widget_message_text js-message_text\">Tool: <div>inner</div> end</div><div>after</div>";
        assert_eq!(strip_html(inner(part, part.find("tgme_widget_message_text").unwrap())), "Tool:\ninner\nend");
    }

    #[test]
    fn tags_are_tidied_and_search_filters() {
        assert_eq!(tags(&json!(["#Rust", "Desktop App", "rust", ""])), vec!["rust", "desktop-app"]);
        let items = vec![
            LibraryItem { id: 1, title: "Tauri".into(), category: "Dev tools".into(), tags: vec!["rust".into()], ..Default::default() },
            LibraryItem { id: 2, title: "Ollama".into(), category: "AI agents".into(), tags: vec!["llm".into()], ..Default::default() },
        ];
        assert_eq!(search(&items, "", Some("dev tools"), None).len(), 1);
        assert_eq!(search(&items, "", None, Some("#llm"))[0].id, 2);
        assert_eq!(search(&items, "tauri rust", None, None)[0].id, 1);
        assert_eq!(overview(&items)["categories"].as_array().unwrap().len(), 2);
    }
}

#[cfg(test)]
mod live {
    /// Reads real sources over the network: `cargo test --release live_sources -- --ignored --nocapture`.
    #[test]
    #[ignore]
    fn live_sources() {
        for s in ["@durov", "https://github.com/tauri-apps/tauri", "https://www.youtube.com/watch?v=dQw4w9WgXcQ", "https://blog.rust-lang.org/"] {
            match super::read(s, None) {
                Ok(v) => {
                    let text = v.to_string();
                    println!("OK {s}: {} chars; {}", text.len(), text.chars().take(300).collect::<String>());
                }
                Err(e) => println!("ERR {s}: {e}"),
            }
        }
    }
}

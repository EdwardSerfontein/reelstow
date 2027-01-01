//! Albums. An album is found in Apple's iTunes catalogue (names, the track list, lengths and
//! the cover). Its songs are then fetched, in this order, until every one is found:
//!
//! 1. a YouTube playlist of the album;
//! 2. the Internet Archive, where people upload albums split into tracks;
//! 3. song by song: a YouTube video, SoundCloud, or the Internet Archive;
//! 4. one long upload of the whole album (a YouTube video or an Internet Archive file),
//!    cut into its songs at its chapters, or else at the catalogue's track lengths.
//!
//! A song only counts as found when its name matches and its length is close to the
//! catalogue's (which also leaves out 30-second previews, live takes and covers).
//! Every file gets the album's tags and cover. Songs already in the album's folder are
//! kept, so trying again only looks for the missing ones.

use std::collections::HashSet;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{anyhow, bail, Context, Result};
use serde_json::Value;

use super::paths::{exe, hidden_command, kill_tree};
use super::podcasts::safe_name;
use super::ytdlp;
use crate::api::types::{AlbumDetail, AlbumFound, AlbumTrack, AppSettings, DownloadItem};

const USER_AGENT: &str =
    concat!("Reelstow/", env!("CARGO_PKG_VERSION"), " (https://github.com/EdwardSerfontein/reelstow)");

const AUDIO_EXTS: &[&str] = &["mp3", "m4a", "opus", "flac", "wav", "ogg", "webm", "aac"];

fn http() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent(USER_AGENT)
        .timeout(Duration::from_secs(25))
        .build()?)
}

fn get_json(url: &str, query: &[(&str, &str)]) -> Result<Value> {
    let text = http()?.get(url).query(query).send()?.error_for_status()?.text()?;
    Ok(serde_json::from_str(&text)?)
}

// ---------------------------------------------------------------- the catalogue

fn s(v: &Value, k: &str) -> String {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("").to_string()
}

fn year_of(v: &Value) -> Option<i32> {
    s(v, "releaseDate").get(..4).and_then(|y| y.parse().ok())
}

/// Apple's picture address in another size ("…/100x100bb.jpg" → "…/600x600bb.jpg").
fn artwork(v: &Value, size: u32) -> Option<String> {
    let url = s(v, "artworkUrl100");
    (!url.is_empty()).then(|| url.replace("100x100bb", &format!("{size}x{size}bb")))
}

/// Albums (and EPs) matching the words, most relevant first.
pub fn find(query: &str) -> Result<Vec<AlbumFound>> {
    let q = query.trim();
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let v = get_json(
        "https://itunes.apple.com/search",
        &[("term", q), ("media", "music"), ("entity", "album"), ("limit", "50")],
    )
    .context("the album search didn't answer")?;
    let mut seen = HashSet::new();
    Ok(v.get("results")
        .and_then(|r| r.as_array())
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|r| s(r, "wrapperType") == "collection")
        .filter_map(|r| {
            let track_count = r.get("trackCount").and_then(|n| n.as_u64()).unwrap_or(0) as u32;
            // Singles aren't albums.
            if track_count < 3 {
                return None;
            }
            let id = r.get("collectionId").and_then(|n| n.as_u64())?.to_string();
            let title = s(r, "collectionName");
            let artist = s(r, "artistName");
            // The store lists some albums twice (clean and explicit): keep one.
            if !seen.insert((title.to_lowercase(), artist.to_lowercase(), track_count)) {
                return None;
            }
            Some(AlbumFound { id, title, artist, year: year_of(r), track_count, cover_url: artwork(r, 300) })
        })
        .take(30)
        .collect())
}

/// An album's songs, in order.
pub fn detail(id: &str) -> Result<AlbumDetail> {
    let v = get_json("https://itunes.apple.com/lookup", &[("id", id), ("entity", "song"), ("limit", "300")])
        .context("the album's track list didn't load")?;
    let results = v.get("results").and_then(|r| r.as_array()).cloned().unwrap_or_default();
    let album = results
        .iter()
        .find(|r| s(r, "wrapperType") == "collection")
        .ok_or_else(|| anyhow!("that album isn't in the catalogue any more"))?;
    let mut tracks: Vec<AlbumTrack> = results
        .iter()
        .filter(|r| s(r, "wrapperType") == "track" && s(r, "kind") == "song")
        .map(|r| AlbumTrack {
            disc: r.get("discNumber").and_then(|n| n.as_u64()).unwrap_or(1).max(1) as u32,
            number: r.get("trackNumber").and_then(|n| n.as_u64()).unwrap_or(0) as u32,
            title: s(r, "trackName"),
            artist: s(r, "artistName"),
            length_secs: r.get("trackTimeMillis").and_then(|n| n.as_f64()).map(|ms| ms / 1000.0),
        })
        .collect();
    tracks.sort_by_key(|t| (t.disc, t.number));
    if tracks.is_empty() {
        bail!("the catalogue has no track list for that album");
    }
    Ok(AlbumDetail {
        id: id.to_string(),
        title: s(album, "collectionName"),
        artist: s(album, "artistName"),
        year: year_of(album),
        genre: s(album, "primaryGenreName"),
        cover_url: artwork(album, 600),
        tracks,
    })
}

// ---------------------------------------------------------------- matching names

/// Words that say nothing about which song it is.
const NOISE: &[&str] = &[
    "the", "a", "an", "and", "remaster", "remastered", "version", "mono", "stereo", "mix", "edit", "feat",
    "ft", "featuring", "single", "album", "official", "audio", "video", "lyrics", "lyric", "hd", "hq", "4k",
    "full", "topic", "vevo", "music", "track", "original", "deluxe", "edition", "bonus", "explicit", "clean",
];

/// Words that mark another recording than the album's.
const OTHER_TAKE: &[&str] = &[
    "live", "remix", "cover", "karaoke", "instrumental", "acoustic", "sped", "slowed", "nightcore", "8d",
    "reverb", "demo", "rehearsal", "piano", "tribute", "reaction", "lesson", "tutorial", "guitar", "drum",
    "bass", "ringtone", "preview", "snippet", "loop", "extended", "reprise",
];

fn words(text: &str) -> Vec<String> {
    let lowered = text.to_lowercase().replace('&', " and ");
    let mut out = Vec::new();
    let mut cur = String::new();
    for c in lowered.chars() {
        if c.is_alphanumeric() {
            cur.push(fold(c));
        } else if c == '\'' || c == '\u{2019}' {
            // "don't" → "dont"
        } else if !cur.is_empty() {
            out.push(std::mem::take(&mut cur));
        }
    }
    if !cur.is_empty() {
        out.push(cur);
    }
    out
}

/// Accented letters as plain ones, so "Beyoncé" matches "Beyonce".
fn fold(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' => 'a',
        'ç' => 'c',
        'è' | 'é' | 'ê' | 'ë' => 'e',
        'ì' | 'í' | 'î' | 'ï' => 'i',
        'ñ' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' => 'o',
        'ù' | 'ú' | 'û' | 'ü' => 'u',
        'ý' | 'ÿ' => 'y',
        c => c,
    }
}

fn key_words(text: &str) -> HashSet<String> {
    words(text).into_iter().filter(|w| !NOISE.contains(&w.as_str())).collect()
}

/// The name without what's in brackets ("Don't Talk (Put Your Head On My Shoulder)" → "Don't Talk").
fn main_part(title: &str) -> &str {
    let cut = title.find(['(', '[']).unwrap_or(title.len());
    let main = title[..cut].trim();
    if main.is_empty() { title } else { main }
}

/// How well `candidate` (an upload's name) names the song `wanted` by `artist`: about 1.0
/// for a clear match, 0.0 for another recording (live, remix, cover…) or another song.
pub fn name_match(wanted: &str, candidate: &str, artist: &str) -> f64 {
    let all_wanted: HashSet<String> = words(wanted).into_iter().collect();
    let cand = key_words(candidate);
    if OTHER_TAKE.iter().any(|w| cand.contains(*w) && !all_wanted.contains(*w)) {
        return 0.0;
    }
    let need = key_words(main_part(wanted));
    let need = if need.is_empty() { key_words(wanted) } else { need };
    if need.is_empty() {
        return 0.0;
    }
    let hits = need.iter().filter(|w| cand.contains(*w)).count() as f64 / need.len() as f64;
    let by: HashSet<String> = words(artist).into_iter().collect();
    let extra = cand.iter().filter(|w| !all_wanted.contains(*w) && !by.contains(*w)).count();
    hits - 0.08 * extra.min(5) as f64
}

/// Whether an upload's length fits the song's (unknown lengths pass only if `unknown_ok`).
pub fn length_fits(wanted: Option<f64>, got: Option<f64>, unknown_ok: bool) -> bool {
    match (wanted, got) {
        (Some(w), Some(g)) => (w - g).abs() <= 12f64.max(w * 0.07),
        _ => unknown_ok,
    }
}

const GOOD_MATCH: f64 = 0.75;

// ---------------------------------------------------------------- YouTube's block

fn youtube_usable() -> bool {
    !matches!(ytdlp::youtube_gate(), ytdlp::YoutubeGate::Closed(_))
}

/// Notes YouTube's refusal, if that's what the error is.
fn note_block(e: &anyhow::Error) -> bool {
    ytdlp::note_youtube_block(&format!("{e:#}"))
}

// ---------------------------------------------------------------- finding songs

/// One upload as a search lists it.
struct Upload {
    title: String,
    url: String,
    length: Option<f64>,
    by: String,
}

fn uploads(v: &Value) -> Vec<Upload> {
    v.get("entries")
        .and_then(|e| e.as_array())
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|e| {
            let url = [s(e, "url"), s(e, "webpage_url")].into_iter().find(|u| !u.is_empty())?;
            Some(Upload {
                title: s(e, "title"),
                url,
                length: e.get("duration").and_then(|d| d.as_f64()),
                by: [s(e, "channel"), s(e, "uploader")].into_iter().find(|u| !u.is_empty()).unwrap_or_default(),
            })
        })
        .collect()
}

fn list(settings: &AppSettings, target: &str, max: u32) -> Result<Vec<Upload>> {
    let mut args = ytdlp::base_args(settings);
    args.extend(["-J", "--flat-playlist", "--no-warnings", "--socket-timeout", "20"].map(String::from));
    args.push("--playlist-end".into());
    args.push(max.to_string());
    args.push("--".into());
    args.push(target.to_string());
    Ok(uploads(&ytdlp::run_json(&args)?))
}

/// Text for a web address: letters, digits and "-._~" as they are, the rest as %XX.
fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn url_words(text: &str) -> String {
    text.split_whitespace().map(encode).collect::<Vec<_>>().join("+")
}

/// The best upload for a song: a good name match whose length fits, preferring the
/// artist's own channel.
fn best_upload<'a>(t: &AlbumTrack, artist: &str, found: &'a [Upload], unknown_length_ok: bool) -> Option<&'a Upload> {
    let by_artist = key_words(artist);
    found
        .iter()
        .filter(|u| length_fits(t.length_secs, u.length, unknown_length_ok))
        .map(|u| {
            let mut score = name_match(&t.title, &u.title, artist);
            let by = key_words(&u.by);
            if !by_artist.is_empty() && by_artist.iter().all(|w| by.contains(w)) {
                score += 0.1;
            }
            (score, u)
        })
        .filter(|(score, _)| *score >= GOOD_MATCH)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, u)| u)
}

/// A YouTube playlist of the album: an address for each song it has (None where it lacks one).
fn youtube_playlist(settings: &AppSettings, album: &AlbumDetail, stop: &dyn Fn() -> bool) -> Result<Vec<Option<String>>> {
    let search = format!(
        "https://www.youtube.com/results?search_query={}&sp=EgIQAw%253D%253D",
        url_words(&format!("{} {}", album.artist, album.title))
    );
    let mut candidates: Vec<(f64, Upload)> = list(settings, &search, 10)?
        .into_iter()
        .map(|u| (name_match(&album.title, &u.title, &album.artist), u))
        .filter(|(score, _)| *score >= 0.6)
        .collect();
    candidates.sort_by(|a, b| b.0.total_cmp(&a.0));
    let mut best: Vec<Option<String>> = vec![None; album.tracks.len()];
    let mut best_count = 0;
    for (_, playlist) in candidates.into_iter().take(4) {
        if stop() {
            break;
        }
        let entries = list(settings, &playlist.url, (album.tracks.len() * 2 + 10) as u32)?;
        let mut used = HashSet::new();
        let found: Vec<Option<String>> = album
            .tracks
            .iter()
            .map(|t| {
                let pick = entries
                    .iter()
                    .enumerate()
                    .filter(|(i, u)| !used.contains(i) && length_fits(t.length_secs, u.length, true))
                    .map(|(i, u)| (name_match(&t.title, &u.title, &album.artist), i, u))
                    .filter(|(score, _, _)| *score >= GOOD_MATCH)
                    .max_by(|a, b| a.0.total_cmp(&b.0))?;
                used.insert(pick.1);
                Some(pick.2.url.clone())
            })
            .collect();
        let count = found.iter().filter(|f| f.is_some()).count();
        if count > best_count {
            best_count = count;
            best = found;
        }
        if best_count == album.tracks.len() {
            break;
        }
    }
    // A playlist with few of the songs is probably something else.
    if best_count * 10 < album.tracks.len() * 6 {
        return Ok(vec![None; album.tracks.len()]);
    }
    Ok(best)
}

fn youtube_song(settings: &AppSettings, artist: &str, t: &AlbumTrack) -> Result<Option<String>> {
    let found = list(settings, &format!("ytsearch5:{artist} {}", t.title), 5)?;
    Ok(best_upload(t, artist, &found, false).map(|u| u.url.clone()))
}

fn soundcloud_song(settings: &AppSettings, artist: &str, t: &AlbumTrack) -> Result<Option<String>> {
    let found = list(settings, &format!("scsearch8:{artist} {}", main_part(&t.title)), 8)?;
    // SoundCloud's official uploads are often 30-second previews: the length must fit.
    Ok(best_upload(t, artist, &found, false).map(|u| u.url.clone()))
}

/// A long upload of the whole album on YouTube, with its length.
fn youtube_whole_album(settings: &AppSettings, album: &AlbumDetail) -> Result<Option<(String, f64)>> {
    let Some(total) = total_length(album) else { return Ok(None) };
    let found = list(settings, &format!("ytsearch8:{} {} full album", album.artist, album.title), 8)?;
    Ok(found
        .into_iter()
        .filter(|u| u.length.is_some_and(|l| (l - total).abs() <= 90f64.max(total * 0.06)))
        .map(|u| (name_match(&album.title, &u.title, &album.artist), u))
        .filter(|(score, _)| *score >= 0.6)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, u)| (u.url.clone(), u.length.unwrap_or(total))))
}

fn total_length(album: &AlbumDetail) -> Option<f64> {
    album.tracks.iter().map(|t| t.length_secs).sum()
}

// ---------------------------------------------------------------- the Internet Archive

struct ArchiveFile {
    url: String,
    title: String,
    length: Option<f64>,
    format_rank: u8,
}

fn archive_search(query: &str) -> Result<Vec<String>> {
    let v = get_json(
        "https://archive.org/advancedsearch.php",
        &[("q", query), ("fl[]", "identifier"), ("fl[]", "collection"), ("rows", "6"), ("output", "json")],
    )?;
    Ok(v.pointer("/response/docs")
        .and_then(|d| d.as_array())
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter(|d| {
            // The Live Music Archive holds concert recordings, not albums.
            let c = d.get("collection").map(|c| c.to_string()).unwrap_or_default();
            !c.contains("etree")
        })
        .map(|d| s(d, "identifier"))
        .filter(|id| !id.is_empty())
        .collect())
}

/// The words that matter, for an Internet Archive search: "The Beach Boys" → (beach AND boys),
/// so it also finds items that name them "Beach Boys".
fn all_words(text: &str) -> String {
    let w: Vec<String> = words(text)
        .into_iter()
        .filter(|w| !["the", "a", "an", "and", "or", "not", "to"].contains(&w.as_str()))
        .collect();
    let w = if w.is_empty() { words(text) } else { w };
    format!("({})", w.join(" AND "))
}

/// "185.8" or "3:05" → seconds.
fn seconds(v: Option<&Value>) -> Option<f64> {
    let text = match v? {
        Value::Number(n) => return n.as_f64(),
        Value::String(t) => t.trim().to_string(),
        _ => return None,
    };
    if let Ok(n) = text.parse::<f64>() {
        return Some(n);
    }
    text.split(':').try_fold(0.0, |acc, part| part.trim().parse::<f64>().ok().map(|p| acc * 60.0 + p))
}

/// An item's sound files, best format first for the chosen preset.
fn archive_files(id: &str, lossless: bool) -> Result<Vec<ArchiveFile>> {
    let v = get_json(&format!("https://archive.org/metadata/{}", encode(id)), &[])?;
    let mut out: Vec<ArchiveFile> = v
        .get("files")
        .and_then(|f| f.as_array())
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|f| {
            let name = s(f, "name");
            let ext = name.rsplit('.').next().unwrap_or("").to_lowercase();
            let format_rank = match ext.as_str() {
                "flac" | "wav" if lossless => 0,
                "flac" | "wav" => 3,
                "mp3" | "m4a" | "aac" => 1,
                "ogg" | "opus" => 2,
                _ => return None,
            };
            let stem = name.rsplit('/').next().unwrap_or(&name);
            let stem = stem.rsplit_once('.').map(|(a, _)| a).unwrap_or(stem).to_string();
            let title = Some(s(f, "title")).filter(|t| !t.is_empty()).unwrap_or(stem);
            let path: Vec<String> = name.split('/').map(encode).collect();
            Some(ArchiveFile {
                url: format!("https://archive.org/download/{}/{}", encode(id), path.join("/")),
                title,
                length: seconds(f.get("length")),
                format_rank,
            })
        })
        .collect();
    out.sort_by_key(|f| f.format_rank);
    Ok(out)
}

fn best_archive_file<'a>(t: &AlbumTrack, artist: &str, files: &'a [ArchiveFile]) -> Option<&'a ArchiveFile> {
    files
        .iter()
        .filter(|f| length_fits(t.length_secs, f.length, false))
        .map(|f| (name_match(&t.title, &f.title, artist) - f.format_rank as f64 * 0.01, f))
        .filter(|(score, _)| *score >= GOOD_MATCH - 0.03)
        .max_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, f)| f)
}

/// What the Internet Archive has of the album: an address per song, and maybe one long
/// file of the whole album.
fn archive_album(album: &AlbumDetail, lossless: bool) -> Result<(Vec<Option<String>>, Option<(String, f64)>)> {
    let query = format!(
        "title:{} AND creator:{} AND mediatype:(audio)",
        all_words(&album.title),
        all_words(&album.artist)
    );
    let mut per_song: Vec<Option<String>> = vec![None; album.tracks.len()];
    let mut whole = None;
    let total = total_length(album);
    for id in archive_search(&query)?.into_iter().take(4) {
        let files = archive_files(&id, lossless)?;
        for (i, t) in album.tracks.iter().enumerate() {
            if per_song[i].is_none() {
                per_song[i] = best_archive_file(t, &album.artist, &files).map(|f| f.url.clone());
            }
        }
        if whole.is_none() {
            if let Some(total) = total {
                whole = files
                    .iter()
                    .find(|f| f.length.is_some_and(|l| (l - total).abs() <= 90f64.max(total * 0.06)))
                    .map(|f| (f.url.clone(), f.length.unwrap_or(total)));
            }
        }
        if per_song.iter().all(|f| f.is_some()) {
            break;
        }
    }
    Ok((per_song, whole))
}

fn archive_song(artist: &str, t: &AlbumTrack, lossless: bool) -> Result<Option<String>> {
    let query = format!(
        "title:{} AND creator:{} AND mediatype:(audio)",
        all_words(main_part(&t.title)),
        all_words(artist)
    );
    for id in archive_search(&query)?.into_iter().take(3) {
        let files = archive_files(&id, lossless)?;
        if let Some(f) = best_archive_file(t, artist, &files) {
            return Ok(Some(f.url.clone()));
        }
    }
    Ok(None)
}

// ---------------------------------------------------------------- saving files

/// yt-dlp's arguments for the sound in the chosen format.
fn format_args(preset: &str) -> Vec<String> {
    let a: &[&str] = match preset {
        "a:m4a" => &["-f", "ba[ext=m4a]/ba/b", "-x", "--audio-format", "m4a"],
        "a:opus" => &["-f", "ba[acodec=opus]/ba/b", "-x", "--audio-format", "opus"],
        "a:flac" => &["-f", "ba/b", "-x", "--audio-format", "flac"],
        "a:wav" => &["-f", "ba/b", "-x", "--audio-format", "wav"],
        _ => &["-f", "ba/b", "-x", "--audio-format", "mp3", "--audio-quality", "0"],
    };
    a.iter().map(|s| s.to_string()).collect()
}

fn ext_for(preset: &str) -> &'static str {
    match preset {
        "a:m4a" => "m4a",
        "a:opus" => "opus",
        "a:flac" => "flac",
        "a:wav" => "wav",
        _ => "mp3",
    }
}

/// ffmpeg's arguments to encode a cut of the album in the chosen format.
fn encode_args(preset: &str) -> &'static [&'static str] {
    match preset {
        "a:m4a" => &["-c:a", "aac", "-b:a", "256k"],
        "a:opus" => &["-c:a", "libopus", "-b:a", "160k"],
        "a:flac" => &["-c:a", "flac"],
        "a:wav" => &["-c:a", "pcm_s16le"],
        _ => &["-c:a", "libmp3lame", "-q:a", "0"],
    }
}

fn progress_template() -> String {
    format!(
        "download:{}%(progress.status)s|%(progress.downloaded_bytes)s|%(progress.total_bytes)s|%(progress.total_bytes_estimate)s|%(progress.speed)s|%(progress.eta)s|NA|NA|NA|NA|NA",
        ytdlp::PROGRESS_TAG
    )
}

/// Saves one upload with yt-dlp as `<base>.<type>`. `keep_as_is`: the sound as the site
/// has it (for cutting later), else converted to the preset's format.
fn fetch(
    url: &str,
    base: &Path,
    preset: &str,
    keep_as_is: bool,
    settings: &AppSettings,
    part: &dyn Fn(f64),
    stop: &dyn Fn() -> bool,
) -> Result<PathBuf> {
    let mut args = ytdlp::base_args(settings);
    if ytdlp::is_youtube(url) {
        args.extend(ytdlp::youtube_pacing(true));
    }
    if settings.speed_limit_kbps > 0 {
        args.push("--limit-rate".into());
        args.push(format!("{}K", settings.speed_limit_kbps));
    }
    args.extend(
        [
            "--newline", "--no-warnings", "--progress", "--no-mtime", "--no-playlist", "--socket-timeout", "30",
            "--retries", "10", "--fragment-retries", "10",
        ]
        .map(String::from),
    );
    args.push("--progress-template".into());
    args.push(progress_template());
    if keep_as_is {
        args.extend(["-f", "ba/b", "--write-info-json"].map(String::from));
    } else {
        args.extend(format_args(preset));
    }
    args.push("-o".into());
    args.push(format!("{}.%(ext)s", base.to_string_lossy().replace('%', "%%")));
    args.push("--print".into());
    args.push("after_move:SAVED|%(filepath)s".into());
    args.push("--".into());
    args.push(url.to_string());

    match run_ytdlp(&args, part, stop) {
        Ok(p) => Ok(p),
        Err(msg) => {
            // The browser's sign-in couldn't be read: once more without it.
            if ytdlp::note_sign_in_problem(&args, &msg) {
                return fetch(url, base, preset, keep_as_is, settings, part, stop);
            }
            Err(anyhow!(msg))
        }
    }
}

fn run_ytdlp(args: &[String], part: &dyn Fn(f64), stop: &dyn Fn() -> bool) -> std::result::Result<PathBuf, String> {
    let mut child = hidden_command(exe("yt-dlp"))
        .args(args)
        .env("PYTHONIOENCODING", "utf-8")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("yt-dlp didn't start: {e}"))?;
    let pid = child.id();
    let (tx, rx) = std::sync::mpsc::channel::<(bool, String)>();
    for (is_err, pipe) in [
        (false, child.stdout.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
        (true, child.stderr.take().map(|s| Box::new(s) as Box<dyn Read + Send>)),
    ] {
        let Some(pipe) = pipe else { continue };
        let tx = tx.clone();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(pipe);
            let mut buf = Vec::new();
            while reader.read_until(b'\n', &mut buf).map(|n| n > 0).unwrap_or(false) {
                let line = String::from_utf8_lossy(&buf).trim_end().to_string();
                buf.clear();
                if tx.send((is_err, line)).is_err() {
                    break;
                }
            }
        });
    }
    drop(tx);
    let mut errors = Vec::new();
    let mut saved = None;
    loop {
        if stop() {
            kill_tree(pid);
            let _ = child.wait();
            return Err("stopped".into());
        }
        match rx.recv_timeout(Duration::from_millis(250)) {
            Ok((is_err, line)) => {
                if let Some(p) = ytdlp::parse_progress(&line) {
                    if p.total > 0 {
                        part((p.downloaded as f64 / p.total as f64).clamp(0.0, 1.0));
                    }
                } else if let Some(f) = line.strip_prefix("SAVED|").filter(|_| !is_err) {
                    saved = Some(PathBuf::from(f.trim()));
                } else if line.starts_with("ERROR:") {
                    errors.push(line.trim_start_matches("ERROR:").trim().to_string());
                }
            }
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
            Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let ok = child.wait().map(|s| s.success()).unwrap_or(false);
    match saved.filter(|p| p.is_file()) {
        Some(p) if ok => Ok(p),
        _ if errors.is_empty() => Err("the download didn't finish".into()),
        _ => Err(errors.join("\n")),
    }
}

/// Where each song starts and ends in one long upload of the album: at its chapters if
/// they line up with the songs, else at the catalogue's lengths (stretched slightly if the
/// upload plays a little faster or slower).
fn cut_points(album: &AlbumDetail, chapters: &[(f64, f64)], upload_length: f64) -> Option<Vec<(f64, f64)>> {
    if chapters.len() == album.tracks.len() {
        return Some(chapters.to_vec());
    }
    let lengths: Vec<f64> = album.tracks.iter().map(|t| t.length_secs).collect::<Option<_>>()?;
    let total: f64 = lengths.iter().sum();
    if total <= 0.0 {
        return None;
    }
    let scale = upload_length / total;
    let scale = if (scale - 1.0).abs() <= 0.06 { scale } else { 1.0 };
    let mut start = 0.0;
    Some(
        lengths
            .iter()
            .map(|l| {
                let end = start + l * scale;
                let part = (start, end);
                start = end;
                part
            })
            .collect(),
    )
}

fn chapters_of(info_json: &Path) -> (Vec<(f64, f64)>, Option<f64>) {
    let Ok(v) = std::fs::read(info_json).map_err(|_| ()).and_then(|b| serde_json::from_slice::<Value>(&b).map_err(|_| ())) else {
        return (Vec::new(), None);
    };
    let chapters = v
        .get("chapters")
        .and_then(|c| c.as_array())
        .map(|a| a.as_slice())
        .unwrap_or_default()
        .iter()
        .filter_map(|c| Some((c.get("start_time")?.as_f64()?, c.get("end_time")?.as_f64()?)))
        .collect();
    (chapters, v.get("duration").and_then(|d| d.as_f64()))
}

/// The length of a sound file, asked of ffprobe.
fn probe_length(path: &Path) -> Option<f64> {
    let out = hidden_command(exe("ffprobe"))
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(path)
        .stdin(Stdio::null())
        .output()
        .ok()?;
    String::from_utf8_lossy(&out.stdout).trim().parse().ok()
}

fn cut(source: &Path, from: f64, to: f64, preset: &str, target: &Path) -> Result<()> {
    let out = hidden_command(exe("ffmpeg"))
        .args(["-hide_banner", "-v", "error", "-y", "-ss", &format!("{from:.3}"), "-i"])
        .arg(source)
        .args(["-t", &format!("{:.3}", (to - from).max(1.0)), "-vn", "-map_metadata", "-1"])
        .args(encode_args(preset))
        .arg(target)
        .stdin(Stdio::null())
        .output()
        .context("starting ffmpeg")?;
    if !out.status.success() {
        bail!("cutting failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    Ok(())
}

/// Writes the album's tags (and cover) into a song's file.
fn tag(path: &Path, album: &AlbumDetail, t: &AlbumTrack, cover: Option<&Path>) -> Result<()> {
    let ext = path.extension().map(|e| e.to_string_lossy().to_lowercase()).unwrap_or_default();
    let tmp = path.with_extension(format!("tagging.{ext}"));
    let discs = album.tracks.iter().map(|t| t.disc).max().unwrap_or(1);
    let on_disc = album.tracks.iter().filter(|x| x.disc == t.disc).count();
    let cover = cover.filter(|_| ["mp3", "m4a", "flac"].contains(&ext.as_str()));
    let mut cmd = hidden_command(exe("ffmpeg"));
    cmd.args(["-hide_banner", "-v", "error", "-y", "-i"]).arg(path);
    if let Some(c) = cover {
        cmd.arg("-i").arg(c);
        cmd.args(["-map", "0:a", "-map", "1:v:0", "-c:a", "copy", "-c:v", "mjpeg", "-disposition:v:0", "attached_pic"]);
    } else {
        cmd.args(["-map", "0:a", "-c", "copy"]);
    }
    cmd.args(["-map_metadata", "-1"]);
    let artist = if t.artist.is_empty() { album.artist.clone() } else { t.artist.clone() };
    let mut meta = vec![
        ("title", t.title.clone()),
        ("artist", artist),
        ("album_artist", album.artist.clone()),
        ("album", album.title.clone()),
        ("track", format!("{}/{}", t.number, on_disc)),
    ];
    if discs > 1 {
        meta.push(("disc", format!("{}/{}", t.disc, discs)));
    }
    if let Some(y) = album.year {
        meta.push(("date", y.to_string()));
    }
    if !album.genre.is_empty() {
        meta.push(("genre", album.genre.clone()));
    }
    for (k, v) in meta {
        cmd.arg("-metadata").arg(format!("{k}={v}"));
    }
    if ext == "mp3" {
        cmd.args(["-id3v2_version", "3", "-write_id3v1", "0"]);
    }
    cmd.arg(&tmp);
    let out = cmd.stdin(Stdio::null()).output().context("starting ffmpeg")?;
    if !out.status.success() || std::fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) == 0 {
        let _ = std::fs::remove_file(&tmp);
        bail!("tagging failed: {}", String::from_utf8_lossy(&out.stderr).trim());
    }
    std::fs::rename(&tmp, path)?;
    Ok(())
}

// ---------------------------------------------------------------- the album job

/// The folder an album is saved in.
pub fn album_folder(output_dir: &str, album: &AlbumDetail) -> PathBuf {
    let name = match album.year {
        Some(y) => format!("{} - {} ({y})", album.artist, album.title),
        None => format!("{} - {}", album.artist, album.title),
    };
    Path::new(output_dir).join(safe_name(&name, 150))
}

fn song_name(album: &AlbumDetail, t: &AlbumTrack) -> String {
    let discs = album.tracks.iter().map(|t| t.disc).max().unwrap_or(1);
    let title = safe_name(&t.title, 120);
    if discs > 1 {
        format!("{}-{:02} - {title}", t.disc, t.number)
    } else {
        format!("{:02} - {title}", t.number)
    }
}

/// A song's file from an earlier try, if there is one.
fn existing(folder: &Path, name: &str) -> Option<PathBuf> {
    AUDIO_EXTS
        .iter()
        .map(|e| folder.join(format!("{name}.{e}")))
        .find(|p| p.is_file() && std::fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false))
}

const SOURCES_FILE: &str = "Sources.txt";
const SOURCE_MARK: &str = " \u{2190} ";

/// Where each song came from, as written by an earlier try ("YouTube: https://…"),
/// for the songs whose files are still there.
fn read_sources(folder: &Path, names: &[String]) -> Vec<String> {
    let text = std::fs::read_to_string(folder.join(SOURCES_FILE)).unwrap_or_default();
    names
        .iter()
        .map(|name| {
            if existing(folder, name).is_none() {
                return String::new();
            }
            text.lines()
                .find_map(|l| l.strip_prefix(name.as_str()).and_then(|r| r.strip_prefix(SOURCE_MARK)))
                .unwrap_or("")
                .to_string()
        })
        .collect()
}

fn write_sources(folder: &Path, names: &[String], sources: &[String]) {
    let mut text = String::from("Where Reelstow found each song.\r\n\r\n");
    for (name, from) in names.iter().zip(sources) {
        if !from.is_empty() {
            text.push_str(&format!("{name}{SOURCE_MARK}{from}\r\n"));
        }
    }
    let _ = std::fs::write(folder.join(SOURCES_FILE), text);
}

/// "9 from YouTube, 4 from SoundCloud", from what [write_sources] wrote.
pub fn sources_summary(item: &DownloadItem) -> String {
    let Ok(album) = serde_json::from_str::<AlbumDetail>(&item.options.album_json) else { return String::new() };
    let folder = album_folder(&item.output_dir, &album);
    let names: Vec<String> = album.tracks.iter().map(|t| song_name(&album, t)).collect();
    let mut counts: Vec<(String, usize)> = Vec::new();
    for from in read_sources(&folder, &names) {
        let Some((site, _)) = from.split_once(": ") else { continue };
        let site = if site.contains("whole album") { "one upload of the whole album" } else { site };
        match counts.iter_mut().find(|(s, _)| s == site) {
            Some((_, c)) => *c += 1,
            None => counts.push((site.to_string(), 1)),
        }
    }
    counts.sort_by(|a, b| b.1.cmp(&a.1));
    counts.iter().map(|(s, c)| format!("{c} from {s}")).collect::<Vec<_>>().join(", ")
}

/// Songs already saved, and songs in the album.
pub fn songs_done(item: &DownloadItem) -> Option<(usize, usize)> {
    let album: AlbumDetail = serde_json::from_str(&item.options.album_json).ok()?;
    let folder = album_folder(&item.output_dir, &album);
    let done = album.tracks.iter().filter(|t| existing(&folder, &song_name(&album, t)).is_some()).count();
    Some((done, album.tracks.len()))
}

/// Progress of an album job, for the download list.
pub struct Report<'a> {
    pub stage: &'a str,
    /// 0.0 – 1.0 for the whole album.
    pub progress: f64,
}

/// Downloads an album (see the top of this file). Returns its folder; fails with a message
/// naming the songs that weren't found anywhere, if some weren't.
pub fn run(
    item: &DownloadItem,
    settings: &AppSettings,
    report: &dyn Fn(Report),
    stop: &dyn Fn() -> bool,
) -> Result<Option<String>> {
    let album: AlbumDetail = serde_json::from_str(&item.options.album_json).context("the album's details are damaged")?;
    let preset = item.preset_key.as_str();
    let lossless = matches!(preset, "a:flac" | "a:wav");
    let folder = album_folder(&item.output_dir, &album);
    std::fs::create_dir_all(&folder).with_context(|| format!("couldn't make {}", folder.display()))?;
    let n = album.tracks.len();
    let names: Vec<String> = album.tracks.iter().map(|t| song_name(&album, t)).collect();
    let mut got: Vec<bool> = names.iter().map(|name| existing(&folder, name).is_some()).collect();
    // Where each song came from, kept from earlier tries.
    let mut sources: Vec<String> = read_sources(&folder, &names);

    let cover = folder.join("cover.jpg");
    if !cover.is_file() {
        if let Some(url) = &album.cover_url {
            if let Ok(bytes) = http().and_then(|c| Ok(c.get(url).send()?.error_for_status()?.bytes()?)) {
                let _ = std::fs::write(&cover, &bytes);
            }
        }
    }
    let cover = cover.is_file().then_some(cover);

    let done = |got: &[bool]| got.iter().filter(|g| **g).count();
    let say = |stage: &str, got: &[bool], part: f64| {
        report(Report { stage, progress: ((done(got) as f64 + part) / n.max(1) as f64).clamp(0.0, 1.0) })
    };
    let check_stop = || if stop() { Err(anyhow!("stopped")) } else { Ok(()) };

    // Saves song `i` from `url`; false if that didn't work.
    let save = |i: usize, url: &str, from: &'static str, got: &mut Vec<bool>, sources: &mut Vec<String>| -> Result<bool> {
        check_stop()?;
        let stage = format!("Song {} of {n} from {from}", i + 1);
        say(&stage, got, 0.0);
        let snapshot = got.clone();
        let part = |f: f64| say(&stage, &snapshot, f * 0.9);
        match fetch(url, &folder.join(&names[i]), preset, false, settings, &part, stop) {
            Ok(path) => {
                say(&format!("Song {} of {n}: writing tags", i + 1), got, 0.95);
                let _ = tag(&path, &album, &album.tracks[i], cover.as_deref());
                got[i] = true;
                sources[i] = format!("{from}: {url}");
                if ytdlp::is_youtube(url) {
                    ytdlp::youtube_worked();
                }
                write_sources(&folder, &names, sources);
                Ok(true)
            }
            Err(e) => {
                check_stop()?;
                if ytdlp::is_youtube(url) {
                    note_block(&e);
                }
                Ok(false)
            }
        }
    };

    // 1. A YouTube playlist of the album.
    if got.contains(&false) && youtube_usable() {
        say("Looking for the album on YouTube", &got, 0.0);
        match youtube_playlist(settings, &album, stop) {
            Ok(urls) => {
                for (i, url) in urls.iter().enumerate() {
                    if let (false, Some(url)) = (got[i], url) {
                        save(i, url, "YouTube", &mut got, &mut sources)?;
                        if !youtube_usable() {
                            break;
                        }
                    }
                }
            }
            Err(e) => {
                note_block(&e);
            }
        }
    }

    // 2. The Internet Archive, as a whole album.
    let mut whole_archive = None;
    if got.contains(&false) {
        check_stop()?;
        say("Looking for the album on the Internet Archive", &got, 0.0);
        if let Ok((urls, whole)) = archive_album(&album, lossless) {
            whole_archive = whole;
            for (i, url) in urls.iter().enumerate() {
                if let (false, Some(url)) = (got[i], url) {
                    save(i, url, "the Internet Archive", &mut got, &mut sources)?;
                }
            }
        }
    }

    // 3. Song by song.
    for i in 0..n {
        if got[i] {
            continue;
        }
        let t = &album.tracks[i];
        say(&format!("Song {} of {n}: searching", i + 1), &got, 0.0);
        if youtube_usable() {
            match youtube_song(settings, &album.artist, t) {
                Ok(Some(url)) => {
                    if save(i, &url, "YouTube", &mut got, &mut sources)? {
                        continue;
                    }
                }
                Ok(None) => {}
                Err(e) => {
                    note_block(&e);
                }
            }
        }
        check_stop()?;
        if let Ok(Some(url)) = soundcloud_song(settings, &album.artist, t) {
            if save(i, &url, "SoundCloud", &mut got, &mut sources)? {
                continue;
            }
        }
        check_stop()?;
        if let Ok(Some(url)) = archive_song(&album.artist, t, lossless) {
            save(i, &url, "the Internet Archive", &mut got, &mut sources)?;
        }
    }

    // 4. One long upload of the whole album, cut into its songs.
    if got.contains(&false) {
        check_stop()?;
        say("Looking for the whole album as one upload", &got, 0.0);
        let mut longs: Vec<(String, f64, &'static str)> = Vec::new();
        if youtube_usable() {
            match youtube_whole_album(settings, &album) {
                Ok(Some((url, len))) => longs.push((url, len, "a YouTube video of the whole album")),
                Ok(None) => {}
                Err(e) => {
                    note_block(&e);
                }
            }
        }
        if let Some((url, len)) = whole_archive {
            longs.push((url, len, "an Internet Archive upload of the whole album"));
        }
        for (url, listed_length, from) in longs {
            if !got.contains(&false) {
                break;
            }
            check_stop()?;
            let base = folder.join("whole album (being cut)");
            let stage = "Downloading the whole album to cut it into songs";
            say(stage, &got, 0.0);
            let snapshot = got.clone();
            let part = |f: f64| say(stage, &snapshot, f * 0.5);
            let source = match fetch(&url, &base, preset, true, settings, &part, stop) {
                Ok(p) => {
                    if ytdlp::is_youtube(&url) {
                        ytdlp::youtube_worked();
                    }
                    p
                }
                Err(e) => {
                    check_stop()?;
                    if ytdlp::is_youtube(&url) {
                        note_block(&e);
                    }
                    continue;
                }
            };
            let info = base.with_extension("info.json");
            let (chapters, info_length) = chapters_of(&info);
            let length = probe_length(&source).or(info_length).unwrap_or(listed_length);
            if let Some(points) = cut_points(&album, &chapters, length) {
                let ext = ext_for(preset);
                for i in 0..n {
                    if got[i] {
                        continue;
                    }
                    check_stop()?;
                    say(&format!("Song {} of {n}: cutting it from the whole album", i + 1), &got, 0.5);
                    let target = folder.join(format!("{}.{ext}", names[i]));
                    let (from_s, to_s) = points[i];
                    if cut(&source, from_s, to_s, preset, &target).is_ok() {
                        let _ = tag(&target, &album, &album.tracks[i], cover.as_deref());
                        got[i] = true;
                        sources[i] = format!("{from}: {url}");
                    }
                }
            }
            write_sources(&folder, &names, &sources);
            let _ = std::fs::remove_file(&source);
            let _ = std::fs::remove_file(&info);
        }
    }

    let count = done(&got);
    let folder_text = folder.to_string_lossy().to_string();
    if count == n {
        return Ok(Some(folder_text));
    }
    let missing: Vec<String> = album
        .tracks
        .iter()
        .zip(&got)
        .filter(|(_, g)| !**g)
        .map(|(t, _)| format!("{}. {}", t.number, t.title))
        .collect();
    let blocked = if youtube_usable() {
        ""
    } else {
        " YouTube is blocking this connection for now, so it wasn't searched fully: try again in a few hours."
    };
    if count == 0 {
        bail!("None of the album's songs were found on YouTube, SoundCloud or the Internet Archive.{blocked}");
    }
    bail!(
        "Got {count} of {n} songs, in {folder_text}. Not found anywhere: {}.{blocked} Trying again only looks for the missing songs.",
        missing.join(", ")
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_the_right_recording() {
        let by = "The Beach Boys";
        assert!(name_match("God Only Knows", "The Beach Boys - God Only Knows (Official Audio)", by) >= GOOD_MATCH);
        assert!(name_match("God Only Knows", "God Only Knows", by) >= GOOD_MATCH);
        assert!(name_match("Don't Talk (Put Your Head On My Shoulder)", "Don't Talk", by) >= GOOD_MATCH);
        assert!(name_match("Wouldn't It Be Nice", "Wouldnt It Be Nice - Stereo Mix", by) >= GOOD_MATCH);
        assert_eq!(name_match("God Only Knows", "God Only Knows (Live At Michigan State University/1966)", by), 0.0);
        assert_eq!(name_match("God Only Knows", "God Only Knows - The Beach Boys (Instrumental Piano)", by), 0.0);
        assert!(name_match("God Only Knows", "Caroline, No", by) < GOOD_MATCH);
        assert!(name_match("Pet Sounds", "Pet Sounds (Full Album)", by) >= 0.6);
        assert!(name_match("Déjà Vu", "Deja Vu", "X") >= GOOD_MATCH);
    }

    #[test]
    fn lengths_must_fit() {
        assert!(length_fits(Some(175.7), Some(177.4), false));
        assert!(length_fits(Some(154.8), Some(145.7), false));
        // A 30-second preview isn't the song.
        assert!(!length_fits(Some(175.7), Some(30.0), false));
        assert!(!length_fits(Some(175.7), None, false));
        assert!(length_fits(Some(175.7), None, true));
    }

    #[test]
    fn cuts_follow_chapters_or_lengths() {
        let album = AlbumDetail {
            tracks: vec![
                AlbumTrack { number: 1, length_secs: Some(100.0), ..Default::default() },
                AlbumTrack { number: 2, length_secs: Some(200.0), ..Default::default() },
            ],
            ..Default::default()
        };
        let chapters = [(0.0, 101.0), (101.0, 303.0)];
        assert_eq!(cut_points(&album, &chapters, 303.0).unwrap(), chapters.to_vec());
        // No chapters: the lengths, stretched to the upload's length.
        let p = cut_points(&album, &[], 306.0).unwrap();
        assert!((p[0].1 - 102.0).abs() < 0.01 && (p[1].1 - 306.0).abs() < 0.01);
        // An upload much longer than the album: lengths as they are.
        let p = cut_points(&album, &[], 400.0).unwrap();
        assert!((p[1].1 - 300.0).abs() < 0.01);
    }

    /// Needs Reelstow's ffmpeg: `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn cuts_a_whole_album_into_tagged_songs() {
        let dir = std::env::temp_dir().join(format!("reelstow-cut-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let whole = dir.join("whole.m4a");
        let out = hidden_command(exe("ffmpeg"))
            .args(["-hide_banner", "-v", "error", "-y", "-f", "lavfi", "-i", "sine=frequency=440:duration=30", "-c:a", "aac"])
            .arg(&whole)
            .output()
            .unwrap();
        assert!(out.status.success());
        let album = AlbumDetail {
            title: "Test Album".into(),
            artist: "Test Artist".into(),
            year: Some(2026),
            tracks: (1..=3)
                .map(|n| AlbumTrack { disc: 1, number: n, title: format!("Song {n}"), length_secs: Some(10.0), ..Default::default() })
                .collect(),
            ..Default::default()
        };
        let length = probe_length(&whole).unwrap();
        let points = cut_points(&album, &[], length).unwrap();
        for (i, t) in album.tracks.iter().enumerate() {
            let target = dir.join(format!("{}.mp3", song_name(&album, t)));
            cut(&whole, points[i].0, points[i].1, "a:mp3", &target).unwrap();
            tag(&target, &album, t, None).unwrap();
            let got = probe_length(&target).unwrap();
            assert!((got - 10.0).abs() < 0.3, "song {} is {got} s", t.number);
        }
        assert!(dir.join("02 - Song 2.mp3").is_file());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sources_are_kept_for_songs_still_there() {
        let dir = std::env::temp_dir().join(format!("reelstow-sources-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let names = vec!["01 - One".to_string(), "02 - Two".to_string()];
        std::fs::write(dir.join("01 - One.mp3"), b"x").unwrap();
        write_sources(&dir, &names, &["SoundCloud: https://soundcloud.com/a".into(), "YouTube: https://youtu.be/b".into()]);
        // The second song's file is gone, so it's looked for again.
        assert_eq!(read_sources(&dir, &names), vec!["SoundCloud: https://soundcloud.com/a".to_string(), String::new()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn archive_lengths_read_both_ways() {
        assert_eq!(seconds(Some(&Value::String("185.8".into()))), Some(185.8));
        assert_eq!(seconds(Some(&Value::String("3:05".into()))), Some(185.0));
        assert_eq!(seconds(Some(&serde_json::json!(12.5))), Some(12.5));
    }
}

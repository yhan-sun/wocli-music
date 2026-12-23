use super::*;
use crate::{model::normalize_id, provider::Provider, store::Paths};
use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Mutex,
    },
};

fn artists(value: &str) -> Vec<String> {
    let mut values = value
        .split(['&', '/', '、', ';', '；', ','])
        .map(normalized)
        .filter(|v| !v.is_empty())
        .collect::<Vec<_>>();
    values.sort();
    values.dedup();
    values
}
fn identity(title: &str, artist: &str) -> Option<(String, Vec<String>)> {
    let title = normalized(title);
    if title.is_empty() {
        return None;
    }
    let artists = artists(artist);
    if artists.is_empty() {
        return None;
    }
    Some((title, artists))
}
fn compatible(entry: &Entry, track: &Track) -> bool {
    // Retain version qualifiers (Live, instrumental, remaster, cover) in title comparison.
    !normalized(&entry.title).is_empty()
        && normalized(&entry.title) == normalized(&track.title)
        && !artists(&entry.artist).is_empty()
        && artists(&entry.artist) == artists(&track.artist)
        && (entry.duration <= 0.0
            || track.duration <= 0.0
            || (entry.duration - track.duration).abs() <= 5.0)
}
/// Normalized lookup tables for a library, built once per resolve/import.
/// Matching used to re-normalize both sides for every entry × known track pair.
struct KnownIndex {
    by_id: HashMap<String, usize>,
    by_identity: HashMap<(String, Vec<String>), Vec<usize>>,
}
impl KnownIndex {
    fn new(known: &[Track]) -> Self {
        let mut by_id = HashMap::with_capacity(known.len());
        let mut by_identity: HashMap<(String, Vec<String>), Vec<usize>> =
            HashMap::with_capacity(known.len());
        for (i, track) in known.iter().enumerate() {
            by_id.entry(track.id.clone()).or_insert(i);
            if let Some(key) = identity(&track.title, &track.artist) {
                by_identity.entry(key).or_default().push(i);
            }
        }
        Self { by_id, by_identity }
    }
    fn cached_matches(&self, entry: &Entry, known: &[Track]) -> Vec<Track> {
        let Some(key) = identity(&entry.title, &entry.artist) else {
            return Vec::new();
        };
        let Some(indices) = self.by_identity.get(&key) else {
            return Vec::new();
        };
        indices
            .iter()
            .map(|i| &known[*i])
            .filter(|track| {
                entry.duration <= 0.0
                    || track.duration <= 0.0
                    || (entry.duration - track.duration).abs() <= 5.0
            })
            .cloned()
            .collect()
    }
}
fn candidates(entry: &mut Entry, tracks: Vec<Track>) {
    let mut seen = HashSet::new();
    let mut exact = tracks
        .iter()
        .filter(|t| compatible(entry, t) && seen.insert(t.id.clone()))
        .cloned()
        .collect::<Vec<_>>();
    if exact.len() > 1 && !entry.album.is_empty() {
        let album = exact
            .iter()
            .filter(|t| normalized(&t.album) == normalized(&entry.album))
            .cloned()
            .collect::<Vec<_>>();
        if album.len() == 1 {
            exact = album;
        }
    }
    if exact.len() == 1 {
        entry.resolved = exact.pop();
        entry.status = MatchState::Matched;
        entry.reason = "歌名、歌手及版本信息一致".into();
        entry.candidates.clear();
    } else {
        entry.status = if exact.is_empty() {
            MatchState::Pending
        } else {
            MatchState::Ambiguous
        };
        entry.reason = if exact.is_empty() {
            "未找到唯一且信息一致的可播放版本"
        } else {
            "有多个匹配版本，请使用 playlist match 手动选择"
        }
        .into();
        entry.candidates = if exact.is_empty() {
            tracks.into_iter().take(5).collect()
        } else {
            exact.into_iter().take(5).collect()
        };
    }
}
fn local(entry: &mut Entry) {
    match Track::local(std::path::Path::new(&entry.path)) {
        Ok(mut track) => {
            track.title = entry.title.clone();
            if !entry.artist.is_empty() {
                track.artist = entry.artist.clone();
            }
            track.album = entry.album.clone();
            track.duration = entry.duration;
            entry.resolved = Some(track);
            entry.status = MatchState::Matched;
            entry.reason = "本地文件存在".into();
        }
        Err(_) => {
            entry.resolved = None;
            entry.status = MatchState::Pending;
            entry.reason = "本地文件不存在，请修复路径后重新导入".into();
        }
    }
}
fn resolve_one_indexed(
    mut entry: Entry,
    known: &[Track],
    index: &KnownIndex,
    provider: Option<&Provider>,
    retry: bool,
) -> Entry {
    if !retry && entry.resolved.is_none() && !entry.reason.is_empty() {
        return entry;
    }
    if entry.status == MatchState::Invalid {
        return entry;
    }
    if entry.manual {
        if let Some(track) = entry.resolved.as_mut() {
            if !track.path.is_empty() {
                if std::path::Path::new(&track.path).is_file() {
                    entry.status = MatchState::Matched;
                    return entry;
                }
            } else if let Ok(id) = normalize_id(&track.id) {
                track.id = id;
                entry.status = MatchState::Matched;
                return entry;
            }
        }
    }
    if !entry.path.is_empty() {
        local(&mut entry);
        return entry;
    }
    // Native backups carry explicit wocli/Kuwo IDs, never foreign provider IDs.
    if let Some(track) = entry.resolved.as_mut() {
        if track.path.is_empty() {
            if let Ok(id) = normalize_id(&track.id) {
                track.id = id;
                entry.status = MatchState::Matched;
                return entry;
            }
        }
    }
    entry.resolved = None;
    entry.candidates.clear();
    if entry.source == "kw" {
        if let Ok(target_id) = normalize_id(&entry.id) {
            let direct = index
                .by_id
                .get(&target_id)
                .map(|i| &known[*i])
                .cloned()
                .or_else(|| provider.and_then(|p| p.details(&entry.id).ok()));
            if let Some(track) = direct {
                if compatible(&entry, &track) {
                    entry.resolved = Some(track);
                    entry.status = MatchState::Matched;
                    entry.reason = "已核对酷我 ID 与曲目信息".into();
                    return entry;
                }
            }
        }
    }
    let cached = index.cached_matches(&entry, known);
    candidates(&mut entry, cached);
    if entry.status == MatchState::Matched {
        return entry;
    }
    if let Some(provider) = provider {
        if entry.artist.trim().is_empty() {
            entry.reason = "缺少歌手，无法可靠自动匹配；请手动选择歌曲".into();
            return entry;
        }
        match provider.search(&format!("{} {}", entry.title, entry.artist), 0, 20) {
            Ok((_, tracks)) => candidates(&mut entry, tracks),
            Err(error) => {
                entry.status = MatchState::Pending;
                entry.reason = format!("搜索失败，可稍后重试：{error}");
            }
        }
    } else if entry.status == MatchState::Pending {
        entry.reason = "离线导入：未在本地曲库找到唯一匹配；可稍后 playlist resolve".into();
    }
    entry
}
#[cfg(test)]
fn resolve_one(entry: Entry, known: &[Track], provider: Option<&Provider>, retry: bool) -> Entry {
    let index = KnownIndex::new(known);
    resolve_one_indexed(entry, known, &index, provider, retry)
}
/// All network work finishes before a caller starts its database transaction.
/// At most four requests run at once; cancellation prevents any subsequent commit.
#[derive(Clone, Copy, Default)]
pub struct ResolveOptions {
    pub offline: bool,
    pub direct: bool,
    pub retry: bool,
}
pub fn resolve(
    list: &mut Playlist,
    known: &[Track],
    paths: &Paths,
    options: ResolveOptions,
    cancel: &AtomicBool,
    progress: impl Fn(usize, usize) + Sync,
) -> Result<()> {
    list.validate()?;
    let settings = paths.settings()?;
    let index = KnownIndex::new(known);
    let input = &list.entries;
    let next = AtomicUsize::new(0);
    let done = AtomicUsize::new(0);
    let results = Mutex::new(vec![None; input.len()]);
    // Resolve identical source entries once, preserving their original positions.
    let mut unique = HashMap::new();
    let mut indices = Vec::with_capacity(input.len());
    let mut jobs = Vec::new();
    for (i, entry) in input.iter().enumerate() {
        let n = *unique
            .entry(serde_json::to_string(entry)?)
            .or_insert_with(|| {
                jobs.push(i);
                jobs.len() - 1
            });
        indices.push(n);
    }
    std::thread::scope(|scope| {
        for _ in 0..4.min(jobs.len()) {
            let (jobs, next, done, results, progress, index) =
                (&jobs, &next, &done, &results, &progress, &index);
            scope.spawn(move || {
                let provider = (!options.offline).then(|| {
                    Provider::with_sources(options.direct || settings.direct, paths.home.clone())
                });
                loop {
                    if cancel.load(Ordering::Relaxed) {
                        break;
                    }
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    let Some(&i) = jobs.get(n) else {
                        break;
                    };
                    let entry = resolve_one_indexed(
                        input[i].clone(),
                        known,
                        index,
                        provider.as_ref(),
                        options.retry,
                    );
                    results.lock().unwrap()[n] = Some(entry);
                    progress(done.fetch_add(1, Ordering::Relaxed) + 1, jobs.len());
                }
            });
        }
    });
    if cancel.load(Ordering::Relaxed) {
        return Err(Error::coded("cancelled", "导入已取消，未写入歌单"));
    }
    let results = results
        .into_inner()
        .map_err(|_| Error::new("歌单解析结果锁定异常"))?;
    list.entries = indices
        .into_iter()
        .filter_map(|n| results.get(n).and_then(|item| item.clone()))
        .collect();
    list.deduplicate();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn conservative_matching_keeps_platform_ids_and_versions_separate() {
        let entry = Entry {
            source: "wy".into(),
            id: "123".into(),
            title: "歌".into(),
            artist: "甲".into(),
            ..Entry::default()
        };
        let wrong = Track {
            id: "123".into(),
            title: "另一首".into(),
            artist: "乙".into(),
            ..Track::default()
        };
        assert!(resolve_one(entry.clone(), &[wrong], None, true)
            .resolved
            .is_none());
        let live = Track {
            id: "1".into(),
            title: "歌 (Live)".into(),
            artist: "甲".into(),
            ..Track::default()
        };
        assert!(resolve_one(entry.clone(), &[live], None, true)
            .resolved
            .is_none());
        let track = Track {
            id: "2".into(),
            title: "歌".into(),
            artist: "甲".into(),
            album: "A".into(),
            ..Track::default()
        };
        let mut second = track.clone();
        second.id = "3".into();
        second.album = "B".into();
        assert_eq!(
            resolve_one(entry.clone(), &[track.clone(), second.clone()], None, true).status,
            MatchState::Ambiguous
        );
        let mut exact = entry;
        exact.album = "A".into();
        assert_eq!(
            resolve_one(exact, &[track, second], None, true)
                .resolved
                .unwrap()
                .id,
            "2"
        );
    }
    #[test]
    fn identity_index_matches_the_linear_compatibility_rules() {
        let known = vec![
            Track {
                id: "a".into(),
                title: "歌".into(),
                artist: "甲 / 乙".into(),
                duration: 240.,
                ..Track::default()
            },
            Track {
                id: "b".into(),
                title: "歌 (Live)".into(),
                artist: "甲".into(),
                duration: 240.,
                ..Track::default()
            },
            Track {
                id: "c".into(),
                title: "歌".into(),
                artist: "甲".into(),
                duration: 250.,
                ..Track::default()
            },
            Track {
                id: "d".into(),
                title: " 歌 ".into(),
                artist: "乙、甲".into(),
                duration: 244.,
                ..Track::default()
            },
            Track {
                id: "e".into(),
                title: "另一首".into(),
                artist: "甲".into(),
                duration: 240.,
                ..Track::default()
            },
        ];
        let index = KnownIndex::new(&known);
        for (title, artist, duration) in [
            ("歌", "甲/乙", 240.),
            ("歌", "乙、甲", 0.),
            ("歌", "甲", 243.),
            ("歌", "丙", 240.),
            ("歌", "", 240.),
            ("歌 (Live)", "甲", 240.),
            ("另一首", "甲", 239.),
            ("不存在", "甲", 240.),
        ] {
            let probe = Entry {
                title: title.into(),
                artist: artist.into(),
                duration,
                ..Entry::default()
            };
            let expected: Vec<_> = known
                .iter()
                .filter(|track| compatible(&probe, track))
                .map(|track| track.id.clone())
                .collect();
            let actual: Vec<_> = index
                .cached_matches(&probe, &known)
                .into_iter()
                .map(|track| track.id)
                .collect();
            assert_eq!(actual, expected, "{title} / {artist} / {duration}");
        }
    }
}

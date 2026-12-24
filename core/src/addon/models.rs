//! Stremio modeli (isto kao Models.kt / models.py).

use crate::json::*;
use serde_json::{json, Value};
use std::sync::{Arc, OnceLock};

#[derive(Debug, Clone)]
pub struct Resource {
    pub name: String,
    pub types: Option<Vec<String>>,
    pub id_prefixes: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub struct ExtraDef {
    pub name: String,
    pub is_required: bool,
    pub options: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct CatalogDef {
    pub type_: String,
    pub id: String,
    pub name: Option<String>,
    pub extras: Vec<ExtraDef>,
}

impl CatalogDef {
    pub fn requires_extra(&self) -> bool {
        self.extras.iter().any(|e| e.is_required)
    }
    pub fn supports(&self, extra: &str) -> bool {
        self.extras.iter().any(|e| e.name == extra)
    }
    pub fn parse(o: &Value) -> Option<CatalogDef> {
        let t = jstr(o, "type")?;
        let i = jstr(o, "id")?;
        let mut extras: Vec<ExtraDef> = vec![];
        for e in jarr(o, "extra").map(|a| a.as_slice()).unwrap_or(&[]) {
            if !e.is_object() {
                continue;
            }
            let Some(n) = jstr(e, "name") else { continue };
            extras.push(ExtraDef { name: n, is_required: jbool(e, "isRequired", false), options: strings(jarr(e, "options")) });
        }
        // Stariji format manifesta: extraSupported / extraRequired
        let required = strings(jarr(o, "extraRequired"));
        for n in strings(jarr(o, "extraSupported")) {
            if !extras.iter().any(|x| x.name == n) {
                let req = required.contains(&n);
                extras.push(ExtraDef { name: n, is_required: req, options: vec![] });
            }
        }
        // stari manifesti drže izbor žanrova u "genres" kataloga
        let genres = strings(jarr(o, "genres"));
        if !genres.is_empty() {
            for x in extras.iter_mut() {
                if x.name == "genre" && x.options.is_empty() {
                    x.options = genres.clone();
                }
            }
        }
        Some(CatalogDef { type_: t, id: i, name: jstr(o, "name"), extras })
    }
    pub fn genre_extra(&self) -> Option<&ExtraDef> {
        self.extras.iter().find(|e| e.name == "genre")
    }
    /// Za Istraži: jedini obavezni dodatak sme da bude žanr (i tada mora da postoji izbor).
    pub fn discoverable(&self) -> bool {
        if self.extras.iter().any(|e| e.is_required && e.name != "genre") {
            return false;
        }
        match self.genre_extra() {
            Some(g) => !(g.is_required && g.options.is_empty()),
            None => true,
        }
    }
}

#[derive(Debug)]
pub struct Manifest {
    pub raw: Value,
    pub id: String,
    pub name: String,
    pub version: String,
    pub description: Option<String>,
    pub types: Vec<String>,
    pub id_prefixes: Option<Vec<String>>,
    pub resources: Vec<Resource>,
    pub catalogs: Vec<CatalogDef>,
    pub configuration_required: bool,
    pub logo: Option<String>,
}

impl Manifest {
    pub fn new(raw: Value) -> Manifest {
        let id = jstr(&raw, "id").or_else(|| jstr(&raw, "name")).unwrap_or_else(|| "unknown".into());
        let name = jstr(&raw, "name").unwrap_or_else(|| id.clone());
        let bh = jobjv(&raw, "behaviorHints");
        Manifest {
            version: jstr(&raw, "version").unwrap_or_default(),
            description: jstr(&raw, "description"),
            types: strings(jarr(&raw, "types")),
            id_prefixes: jarr(&raw, "idPrefixes").map(|a| strings(Some(a))),
            resources: Self::parse_resources(&raw),
            catalogs: map_objects(jarr(&raw, "catalogs"), CatalogDef::parse),
            configuration_required: bh.map(|b| !b.as_object().map(|m| m.is_empty()).unwrap_or(true) && jbool(b, "configurationRequired", false)).unwrap_or(false),
            logo: jstr(&raw, "logo"),
            id,
            name,
            raw,
        }
    }

    fn parse_resources(raw: &Value) -> Vec<Resource> {
        let Some(arr) = jarr(raw, "resources") else { return vec![] };
        let mut out = vec![];
        for v in arr {
            match v {
                Value::String(s) => out.push(Resource { name: s.clone(), types: None, id_prefixes: None }),
                Value::Object(_) => {
                    let Some(n) = jstr(v, "name") else { continue };
                    out.push(Resource {
                        name: n,
                        types: jarr(v, "types").map(|a| strings(Some(a))),
                        id_prefixes: jarr(v, "idPrefixes").map(|a| strings(Some(a))),
                    });
                }
                _ => {}
            }
        }
        out
    }
}

/// Instalirani Stremio addon: transport URL + keširan manifest.
#[derive(Debug)]
pub struct Addon {
    pub transport_url: String,
    pub manifest: Manifest,
    pub base: String,
}

pub type AddonRef = Arc<Addon>;

impl Addon {
    pub fn new(transport_url: String, manifest: Manifest) -> Addon {
        let u = transport_url.trim();
        let no_query = u.split('?').next().unwrap_or(u);
        let base = match no_query.strip_suffix("/manifest.json") {
            Some(b) => b.to_string(),
            None => no_query.trim_end_matches('/').to_string(),
        };
        Addon { transport_url, manifest, base }
    }
    pub fn name(&self) -> &str {
        &self.manifest.name
    }
    /// Da li addon obrađuje dati resurs za tip i ID (prema types/idPrefixes iz manifesta).
    pub fn supports(&self, resource: &str, type_: &str, id: &str) -> bool {
        let Some(r) = self.manifest.resources.iter().find(|x| x.name == resource) else { return false };
        let types = r.types.as_ref().unwrap_or(&self.manifest.types);
        if !types.is_empty() && !types.iter().any(|t| t == type_) {
            return false;
        }
        let prefixes = r.id_prefixes.as_ref().or(self.manifest.id_prefixes.as_ref());
        if let Some(p) = prefixes {
            if !p.is_empty() && !p.iter().any(|x| id.starts_with(x.as_str())) {
                return false;
            }
        }
        true
    }
    pub fn has_resource(&self, resource: &str) -> bool {
        self.manifest.resources.iter().any(|x| x.name == resource)
    }
    pub fn to_json(&self) -> Value {
        json!({"transportUrl": self.transport_url, "manifest": self.manifest.raw})
    }
}

#[derive(Debug, Clone)]
pub struct MetaPreview {
    pub id: String,
    pub type_: String,
    pub name: String,
    pub poster: Option<String>,
    pub poster_shape: String,
    pub background: Option<String>,
    pub genres: Vec<String>,
    pub progress: f64,
}

impl MetaPreview {
    pub fn parse(o: &Value, fallback_type: &str) -> Option<MetaPreview> {
        let i = jstr(o, "id")?;
        let genres = strings(jarr(o, "genres").or_else(|| jarr(o, "genre")));
        Some(MetaPreview {
            type_: jstr(o, "type").unwrap_or_else(|| fallback_type.to_string()),
            name: jstr(o, "name").unwrap_or_else(|| i.clone()),
            poster: jstr(o, "poster"),
            poster_shape: jstr(o, "posterShape").unwrap_or_else(|| "poster".into()),
            background: jstr(o, "background"),
            genres,
            progress: -1.0,
            id: i,
        })
    }
}

#[derive(Debug, Clone)]
pub struct Video {
    pub id: String,
    pub title: String,
    pub season: Option<i64>,
    pub episode: Option<i64>,
    pub released: Option<String>,
    pub overview: Option<String>,
    pub thumbnail: Option<String>,
    /// (sezona, epizoda) tačno kako ih Stremio čita (oba polja, nenegativni celi brojevi) — za
    /// redosled u Stremio "watched" polju; season/episode iznad su za prikaz.
    pub sinfo: Option<(u32, u32)>,
}

/// Kao serde u stremio-core (u32): samo celobrojni JSON broj (1.0 se ne prihvata).
fn u32_of(v: Option<&Value>) -> Option<u32> {
    match v? {
        Value::Number(n) => n.as_u64().filter(|x| *x < (1u64 << 32)).map(|x| x as u32),
        _ => None,
    }
}

impl Video {
    pub fn label(&self) -> String {
        match (self.season, self.episode) {
            (Some(s), Some(e)) => format!("S{s} E{e} · {}", self.title),
            _ => self.title.clone(),
        }
    }
    pub fn parse(o: &Value) -> Option<Video> {
        let i = jstr(o, "id")?;
        let ep = jint(o, "episode").or_else(|| jint(o, "number"));
        let sinfo = match (u32_of(o.get("season")), u32_of(o.get("episode"))) {
            (Some(s), Some(e)) => Some((s, e)),
            _ => None,
        };
        Some(Video {
            title: jstr(o, "name")
                .or_else(|| jstr(o, "title"))
                .unwrap_or_else(|| ep.map(|e| format!("{} {e}", crate::i18n::tr("Episode", "Epizoda"))).unwrap_or_else(|| i.clone())),
            season: jint(o, "season"),
            episode: ep,
            released: jstr(o, "released").or_else(|| jstr(o, "firstAired")),
            overview: jstr(o, "overview").or_else(|| jstr(o, "description")),
            thumbnail: jstr(o, "thumbnail"),
            sinfo,
            id: i,
        })
    }
    fn released_after(&self, today: &str) -> bool {
        match &self.released {
            Some(r) if r.len() >= 10 => &r[..10] > today,
            _ => false,
        }
    }
}

pub fn today() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}

#[derive(Debug)]
pub struct Meta {
    pub id: String,
    pub type_: String,
    pub name: String,
    pub poster: Option<String>,
    pub background: Option<String>,
    pub description: Option<String>,
    pub release_info: Option<String>,
    pub runtime: Option<String>,
    pub imdb_rating: Option<String>,
    pub genres: Vec<String>,
    pub videos: Vec<Video>,
    pub default_video_id: Option<String>,
    pub logo: Option<String>,
    ordered: OnceLock<Vec<Video>>,
}

impl Meta {
    /// Epizode redom: sezone 1..n, pa specijali (sezona 0) na kraju.
    pub fn ordered_videos(&self) -> &[Video] {
        self.ordered.get_or_init(|| {
            if !self.videos.iter().any(|v| v.season.is_some()) {
                return self.videos.clone();
            }
            let big = i64::from(i32::MAX);
            let mut v = self.videos.clone();
            v.sort_by_key(|x| {
                let s = x.season.unwrap_or(0);
                (if s == 0 { big } else { s }, x.episode.unwrap_or(0))
            }); // stabilno, kao Kotlin sortedWith
            v
        })
    }

    /// Epizode koje su izašle (bez specijala/sezone 0); za "cela serija odgledana".
    pub fn released_episodes(&self) -> Vec<&Video> {
        let today = today();
        let has_seasons = self.videos.iter().any(|v| v.season.is_some());
        self.ordered_videos()
            .iter()
            .filter(|v| !(has_seasons && v.season.unwrap_or(0) == 0))
            .filter(|v| !v.released_after(&today))
            .collect()
    }

    pub fn next_after(&self, video_id: &str) -> Option<&Video> {
        let lst = self.ordered_videos();
        let i = lst.iter().position(|v| v.id == video_id)?;
        let nxt = lst.get(i + 1)?;
        // Posle finala ne prelazi automatski na specijale (sezona 0).
        if nxt.season == Some(0) && lst[i].season != Some(0) {
            return None;
        }
        // Ni na epizodu koja još nije izašla (posle poslednje emitovane nema izvora).
        if nxt.released_after(&today()) {
            return None;
        }
        Some(nxt)
    }

    pub fn parse(o: &Value, fallback_type: &str) -> Option<Meta> {
        let i = jstr(o, "id")?;
        let mut genres = strings(jarr(o, "genres"));
        if genres.is_empty() {
            genres = map_objects(jarr(o, "links"), |l| {
                if jstr(l, "category").unwrap_or_default().to_lowercase() == "genres" {
                    jstr(l, "name")
                } else {
                    None
                }
            });
        }
        let bh = jobjv(o, "behaviorHints");
        Some(Meta {
            type_: jstr(o, "type").unwrap_or_else(|| fallback_type.to_string()),
            name: jstr(o, "name").unwrap_or_else(|| i.clone()),
            poster: jstr(o, "poster"),
            background: jstr(o, "background"),
            description: jstr(o, "description"),
            release_info: jstr(o, "releaseInfo").or_else(|| jstr(o, "year")),
            runtime: jstr(o, "runtime"),
            imdb_rating: jstr(o, "imdbRating"),
            genres,
            videos: map_objects(jarr(o, "videos"), Video::parse),
            default_video_id: bh.and_then(|b| jstr(b, "defaultVideoId")),
            logo: jstr(o, "logo"),
            ordered: OnceLock::new(),
            id: i,
        })
    }

    pub fn preview(&self) -> MetaPreview {
        MetaPreview {
            id: self.id.clone(),
            type_: self.type_.clone(),
            name: self.name.clone(),
            poster: self.poster.clone(),
            poster_shape: "poster".into(),
            background: self.background.clone(),
            genres: self.genres.clone(),
            progress: -1.0,
        }
    }
}

#[derive(Debug, Clone)]
pub struct SubtitleRef {
    pub id: String,
    pub url: String,
    pub lang: String,
    pub origin: String,
}

impl SubtitleRef {
    pub fn parse(o: &Value, origin: &str) -> Option<SubtitleRef> {
        let url = jstr(o, "url")?;
        Some(SubtitleRef {
            id: jstr(o, "id").unwrap_or_else(|| url.clone()),
            lang: jstr(o, "lang").unwrap_or_else(|| "und".into()),
            origin: origin.to_string(),
            url,
        })
    }
}

/// Stremio stream objekat. `raw` se prosleđuje plejeru kao JSON.
#[derive(Debug, Clone)]
pub struct Stream {
    pub raw: Value,
    pub addon_name: String,
    pub url: Option<String>,
    pub info_hash: Option<String>,
    pub file_idx: Option<i64>,
    pub yt_id: Option<String>,
    pub external_url: Option<String>,
    pub name: Option<String>,
    pub title: Option<String>,
    pub binge_group: Option<String>,
    pub filename: Option<String>,
    pub video_size: Option<u64>,
    pub video_hash: Option<String>,
    pub headers: Vec<(String, String)>,
    pub subtitles: Vec<SubtitleRef>,
    pub sources: Vec<String>,
}

impl Stream {
    pub fn new(raw: Value, addon_name: &str) -> Stream {
        let hints = jobjv(&raw, "behaviorHints");
        let mut headers = vec![];
        if let Some(req) = hints.and_then(|h| jobjv(h, "proxyHeaders")).and_then(|p| jobjv(p, "request")) {
            if let Some(m) = req.as_object() {
                for k in m.keys() {
                    if let Some(v) = jstr(req, k) {
                        headers.push((k.clone(), v));
                    }
                }
            }
        }
        Stream {
            url: jstr(&raw, "url"),
            info_hash: jstr(&raw, "infoHash").map(|s| s.to_lowercase()),
            file_idx: jint(&raw, "fileIdx"),
            yt_id: jstr(&raw, "ytId"),
            external_url: jstr(&raw, "externalUrl"),
            name: jstr(&raw, "name"),
            title: jstr(&raw, "description").or_else(|| jstr(&raw, "title")),
            binge_group: hints.and_then(|h| jstr(h, "bingeGroup")),
            filename: hints.and_then(|h| jstr(h, "filename")),
            video_size: hints.and_then(|h| jnum(h, "videoSize")).filter(|v| *v > 0.0).map(|v| v as u64),
            video_hash: hints.and_then(|h| jstr(h, "videoHash")),
            headers,
            subtitles: map_objects(jarr(&raw, "subtitles"), |s| SubtitleRef::parse(s, addon_name)),
            sources: strings(jarr(&raw, "sources")),
            addon_name: addon_name.to_string(),
            raw,
        }
    }
    pub fn is_torrent(&self) -> bool {
        self.url.is_none() && self.info_hash.is_some()
    }
    pub fn is_playable(&self) -> bool {
        self.url.is_some() || self.info_hash.is_some() || self.yt_id.is_some() || self.external_url.is_some()
    }
    /// Dodatni parametri za subtitles zahtev (bolje poklapanje titla sa fajlom).
    pub fn subtitle_extra(&self) -> Vec<(String, String)> {
        let mut out = vec![];
        if let Some(h) = &self.video_hash {
            out.push(("videoHash".to_string(), h.clone()));
        }
        if let Some(s) = self.video_size {
            out.push(("videoSize".to_string(), s.to_string()));
        }
        if let Some(f) = &self.filename {
            out.push(("filename".to_string(), f.clone()));
        }
        out
    }
    pub fn with_url(&self, new_url: &str) -> Stream {
        let mut raw = self.raw.clone();
        if let Some(m) = raw.as_object_mut() {
            m.insert("url".into(), Value::String(new_url.to_string()));
        }
        Stream::new(raw, &self.addon_name)
    }
    pub fn to_json(&self) -> Value {
        json!({"raw": self.raw, "addon": self.addon_name})
    }
    pub fn from_json(o: &Value) -> Stream {
        let raw = o.get("raw").filter(|v| v.is_object()).cloned().unwrap_or_else(|| json!({}));
        Stream::new(raw, o.get("addon").and_then(|v| v.as_str()).unwrap_or(""))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addon_base_and_supports() {
        let m = Manifest::new(json!({
            "id": "x", "name": "X", "types": ["movie", "series"], "idPrefixes": ["tt"],
            "resources": ["catalog", {"name": "stream", "types": ["movie"], "idPrefixes": ["tt", "kitsu"]}],
            "catalogs": [{"type": "movie", "id": "top", "extraSupported": ["search", "genre"], "extraRequired": ["search"], "genres": ["Drama"]}]
        }));
        let a = Addon::new("https://h/abc/manifest.json?x=1".into(), m);
        assert_eq!(a.base, "https://h/abc");
        assert!(a.supports("stream", "movie", "kitsu:1"));
        assert!(!a.supports("stream", "series", "tt1"));
        assert!(a.supports("catalog", "series", "tt1"));
        assert!(!a.supports("catalog", "series", "kitsu:1"));
        let c = &a.manifest.catalogs[0];
        assert!(c.requires_extra());
        assert_eq!(c.genre_extra().unwrap().options, vec!["Drama".to_string()]);
        assert!(!c.discoverable());
    }

    #[test]
    fn ordering_and_next() {
        let m = Meta::parse(
            &json!({"id": "tt1", "name": "S", "videos": [
                {"id": "s0e1", "season": 0, "episode": 1},
                {"id": "s1e2", "season": 1, "episode": 2, "released": "2000-01-01T00:00:00Z"},
                {"id": "s1e1", "season": 1, "episode": 1},
                {"id": "s2e1", "season": 2, "episode": 1, "released": "2999-01-01T00:00:00Z"},
            ]}),
            "series",
        )
        .unwrap();
        let ids: Vec<_> = m.ordered_videos().iter().map(|v| v.id.as_str()).collect();
        assert_eq!(ids, ["s1e1", "s1e2", "s2e1", "s0e1"]);
        assert_eq!(m.next_after("s1e1").unwrap().id, "s1e2");
        assert!(m.next_after("s1e2").is_none()); // nije izašla
        assert_eq!(m.released_episodes().len(), 2);
        assert_eq!(m.videos[0].sinfo, Some((0, 1)));
    }
}

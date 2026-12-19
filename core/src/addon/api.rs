//! Stremio addon protokol: catalog / meta / stream / subtitles (isto kao AddonApi.kt / api.py).

use super::models::*;
use super::store::AddonStore;
use crate::http::{self, enc, HttpError};
use crate::json::*;
use crate::pool;
use crossbeam_channel::Receiver;
use std::sync::Arc;

pub fn url(base: &str, resource: &str, type_: &str, id: &str, extra: &[(String, String)]) -> String {
    let mut s = format!("{base}/{resource}/{}/{}", enc(type_), enc(id));
    if !extra.is_empty() {
        s.push('/');
        s.push_str(&extra.iter().map(|(k, v)| format!("{}={}", enc(k), enc(v))).collect::<Vec<_>>().join("&"));
    }
    s.push_str(".json");
    s
}

pub struct Batch {
    pub index: usize,
    pub addon: AddonRef,
    pub streams: Vec<Stream>,
    pub error: Option<HttpError>,
}

pub fn catalog(addon: &Addon, cat: &CatalogDef, extra: &[(String, String)]) -> Result<Vec<MetaPreview>, HttpError> {
    let o = http::get_json_object(&url(&addon.base, "catalog", &cat.type_, &cat.id, extra), 15_000, true)?;
    Ok(map_objects(jarr(&o, "metas"), |m| MetaPreview::parse(m, &cat.type_)))
}

/// Meta iz prvog addona koji je podržava; addon iz kog je stavka došla ima prednost.
pub fn meta(store: &AddonStore, type_: &str, id: &str, preferred_base: Option<&str>) -> Option<Meta> {
    let mut candidates: Vec<AddonRef> = store.all().iter().filter(|a| a.supports("meta", type_, id)).cloned().collect();
    candidates.sort_by_key(|a| if Some(a.base.as_str()) == preferred_base { 0 } else { 1 });
    for a in candidates {
        if let Ok(o) = http::get_json_object(&url(&a.base, "meta", type_, id, &[]), 15_000, true) {
            if let Some(m) = jobjv(&o, "meta") {
                return Meta::parse(m, type_);
            }
        }
    }
    None
}

pub fn stream_addons(store: &AddonStore, type_: &str, id: &str) -> Vec<AddonRef> {
    store.all().iter().filter(|a| a.supports("stream", type_, id)).cloned().collect()
}

/// Paralelno pita sve stream addone; svaki odgovor stiže čim je spreman.
pub fn streams(addons: Vec<AddonRef>, type_: &str, id: &str) -> Receiver<Batch> {
    let (tx, rx) = crossbeam_channel::unbounded();
    for (i, a) in addons.into_iter().enumerate() {
        let tx = tx.clone();
        let (t, d) = (type_.to_string(), id.to_string());
        pool::net().execute(move || {
            let b = match http::get_json_object(&url(&a.base, "stream", &t, &d, &[]), 25_000, true) {
                Ok(o) => {
                    let name = a.name().to_string();
                    let ss = map_objects(jarr(&o, "streams"), |so| {
                        let s = Stream::new(so.clone(), &name);
                        s.is_playable().then_some(s)
                    });
                    Batch { index: i, addon: a, streams: ss, error: None }
                }
                Err(e) => Batch { index: i, addon: a, streams: vec![], error: Some(e) },
            };
            let _ = tx.send(b);
        });
    }
    rx
}

pub fn subtitles(store: &AddonStore, type_: &str, id: &str, extra: &[(String, String)]) -> Vec<SubtitleRef> {
    let addons: Vec<AddonRef> = store.all().iter().filter(|a| a.supports("subtitles", type_, id)).cloned().collect();
    let (t, d, ex) = (type_.to_string(), id.to_string(), Arc::new(extra.to_vec()));
    // redosled addona (kao awaitAll)
    pool::map_ordered(pool::net(), addons, move |a| {
        match http::get_json_object(&url(&a.base, "subtitles", &t, &d, &ex), 12_000, true) {
            Ok(o) => map_objects(jarr(&o, "subtitles"), |s| SubtitleRef::parse(s, a.name())),
            Err(_) => vec![],
        }
    })
    .into_iter()
    .flatten()
    .collect()
}

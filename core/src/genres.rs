//! Nazivi žanrova na srpskom (isto kao Genres.kt).
//!
//! Addoni (Cinemeta, TMDB…) šalju žanrove na engleskom; u katalog se šalje originalna vrednost,
//! a na ekranu piše prevod. Nepoznat žanr ostaje kakav jeste.

static SR: [(&str, &str); 38] = [
    ("action", "Akcija"),
    ("action & adventure", "Akcija i avantura"),
    ("adventure", "Avantura"),
    ("animation", "Animacija"),
    ("anime", "Anime"),
    ("biography", "Biografija"),
    ("comedy", "Komedija"),
    ("crime", "Krimi"),
    ("documentary", "Dokumentarni"),
    ("drama", "Drama"),
    ("family", "Porodični"),
    ("fantasy", "Fantastika"),
    ("film-noir", "Film noar"),
    ("game-show", "Kviz"),
    ("history", "Istorijski"),
    ("horror", "Horor"),
    ("kids", "Za decu"),
    ("music", "Muzika"),
    ("musical", "Mjuzikl"),
    ("mystery", "Misterija"),
    ("news", "Vesti"),
    ("reality", "Rijaliti"),
    ("reality-tv", "Rijaliti"),
    ("romance", "Romansa"),
    ("sci-fi", "Naučna fantastika"),
    ("sci-fi & fantasy", "Naučna fantastika i fantastika"),
    ("science fiction", "Naučna fantastika"),
    ("short", "Kratki"),
    ("soap", "Sapunica"),
    ("sport", "Sport"),
    ("sports", "Sport"),
    ("talk", "Tok šou"),
    ("talk-show", "Tok šou"),
    ("thriller", "Triler"),
    ("tv movie", "TV film"),
    ("war", "Ratni"),
    ("war & politics", "Rat i politika"),
    ("western", "Vestern"),
];

pub fn genre_label(value: &str) -> String {
    if !crate::i18n::is_sr() {
        return value.trim().to_string();
    }
    let k = value.trim().to_lowercase();
    match SR.binary_search_by(|(a, _)| (*a).cmp(k.as_str())) {
        Ok(i) => SR[i].1.to_string(),
        Err(_) => value.to_string(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn labels() {
        let _g = crate::i18n::TEST_LOCK.lock().unwrap();
        crate::i18n::set_lang("en");
        assert_eq!(super::genre_label(" Sci-Fi "), "Sci-Fi");
        crate::i18n::set_lang("sr");
        assert_eq!(super::genre_label(" Sci-Fi "), "Naučna fantastika");
        assert_eq!(super::genre_label("Xyz"), "Xyz");
        crate::i18n::set_lang("en");
    }
}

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

/// Najveći broj žanrova koji mogu da se kombinuju u Discover-u.
pub const MAX_MULTI_GENRES: usize = 3;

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

/// Kanonski oblik jednog žanra (ujednačava sinonime između addona, npr. Sci-Fi <-> Science Fiction).
fn canonical(raw: &str) -> &'static str {
    match raw.trim().to_lowercase().as_str() {
        "science fiction" | "sci-fi" | "scifi" => "sci-fi",
        "sports" | "sport" => "sport",
        "reality-tv" | "reality" => "reality",
        "talk-show" | "talk" => "talk",
        "game-show" => "game-show",
        _ => "",
    }
}

/// Da li stavka sa žanrom `item_g` zadovoljava traženi žanr `want` (podržava i složene nazive poput "Action & Adventure").
fn genre_matches_one(item_g: &str, want: &str) -> bool {
    let ig = item_g.trim().to_lowercase();
    let wg = want.trim().to_lowercase();
    if ig.is_empty() || wg.is_empty() {
        return false;
    }
    if ig == wg {
        return true;
    }
    let ic = canonical(&ig);
    let wc = canonical(&wg);
    if !ic.is_empty() && ic == wc {
        return true;
    }
    // Složeni žanrovi koje šalje TMDB/Cinemeta (npr. "Action & Adventure", "Sci-Fi & Fantasy", "War & Politics")
    for part in ig.split('&').map(str::trim) {
        if part == wg {
            return true;
        }
        let pc = canonical(part);
        if !pc.is_empty() && pc == wc {
            return true;
        }
    }
    false
}

/// Da li lista žanrova stavke sadrži SVE tražene žanrove.
pub fn matches_all(item_genres: &[String], wanted: &[String]) -> bool {
    if wanted.is_empty() {
        return true;
    }
    if item_genres.is_empty() {
        return false;
    }
    wanted.iter().all(|w| item_genres.iter().any(|ig| genre_matches_one(ig, w)))
}

/// Bira najuži (najređi) žanr iz kombinacije za primarni upit katalogu da bi već prva stranica
/// dala najviše poklapanja (npr. za "Action + Animation" prvo traži "Animation", pa filtrira "Action").
pub fn pick_primary(wanted: &[String]) -> Option<&str> {
    if wanted.is_empty() {
        return None;
    }
    // Veća vrednost = ređi/specifičniji žanr (bolji za primarni upit).
    fn specificity(g: &str) -> i32 {
        match g.trim().to_lowercase().as_str() {
            "film-noir" => 100,
            "anime" => 95,
            "western" => 92,
            "musical" => 90,
            "game-show" | "news" | "talk-show" | "talk" | "short" | "soap" => 88,
            "war" | "war & politics" => 84,
            "sport" | "sports" => 82,
            "biography" | "history" => 80,
            "music" => 78,
            "animation" => 76,
            "documentary" | "reality" | "reality-tv" => 74,
            "kids" | "family" => 70,
            "sci-fi" | "science fiction" | "sci-fi & fantasy" => 65,
            "fantasy" => 62,
            "horror" => 60,
            "mystery" => 56,
            "crime" => 52,
            "adventure" | "action & adventure" => 48,
            "romance" => 44,
            "thriller" => 40,
            "action" => 35,
            "comedy" => 25,
            "drama" => 10,
            _ => 72, // nepoznati/specijalni žanrovi addona su obično uski
        }
    }
    wanted.iter().max_by_key(|g| specificity(g)).map(String::as_str)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn labels() {
        let _g = crate::i18n::TEST_LOCK.lock().unwrap();
        crate::i18n::set_lang("en");
        assert_eq!(genre_label(" Sci-Fi "), "Sci-Fi");
        crate::i18n::set_lang("sr");
        assert_eq!(genre_label(" Sci-Fi "), "Naučna fantastika");
        assert_eq!(genre_label("Xyz"), "Xyz");
        crate::i18n::set_lang("en");
    }

    #[test]
    fn multi_genre_matching_and_primary() {
        let aot = vec!["Animation".into(), "Action".into(), "Adventure".into()];
        assert!(matches_all(&aot, &["Animation".into(), "Action".into()]));
        assert!(matches_all(&aot, &["animation".into(), "action".into(), "adventure".into()]));
        assert!(!matches_all(&aot, &["Animation".into(), "Horror".into()]));
        // Sinonimi i složeni žanrovi
        let scifi_show = vec!["Sci-Fi & Fantasy".into(), "Action & Adventure".into()];
        assert!(matches_all(&scifi_show, &["Science Fiction".into(), "Action".into(), "Fantasy".into()]));
        // Primarni žanr: uži ima prednost nad širim
        assert_eq!(pick_primary(&["Action".into(), "Animation".into()]), Some("Animation"));
        assert_eq!(pick_primary(&["Drama".into(), "Action".into(), "Anime".into()]), Some("Anime"));
    }
}

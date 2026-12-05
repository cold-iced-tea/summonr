//! Local readings of the Marain inscription. All operational labels remain English.
use std::env;

/// Atomic creation makes the initial movement unique even with two launches.
pub fn first_launch() -> bool {
    use std::{fs, path::PathBuf};
    let path = |key| {
        env::var_os(key)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
    };
    let state = path("SUMMONR_HOME").map(|p| p.join("state")).or_else(|| {
        path("XDG_STATE_HOME")
            .filter(|p| p.is_absolute())
            .or_else(|| path("HOME").map(|p| p.join(".local/state")))
            .map(|p| p.join("summonr"))
    });
    state.is_some_and(|dir| {
        let dir = dir.join("desktop");
        fs::create_dir_all(&dir).is_ok() && fs::File::create_new(dir.join("opened")).is_ok()
    })
}

pub struct Reading {
    idle: &'static str,
    working: &'static str,
    waiting: &'static str,
    offline: &'static str,
    connecting: &'static str,
}

const EN: Reading = Reading {
    idle: "it rests in an empty palm",
    working: "working",
    waiting: "waiting",
    offline: "offline",
    connecting: "connecting",
};
const ES: Reading = Reading {
    idle: "descansa en una palma vacía",
    working: "en curso",
    waiting: "en espera",
    offline: "sin conexión",
    connecting: "conectando",
};
const FR: Reading = Reading {
    idle: "il repose au creux d’une paume vide",
    working: "en cours",
    waiting: "en attente",
    offline: "hors ligne",
    connecting: "connexion en cours",
};
const DE: Reading = Reading {
    idle: "es ruht in einer leeren Hand",
    working: "in Arbeit",
    waiting: "wartend",
    offline: "offline",
    connecting: "Verbindung wird aufgebaut",
};

impl Reading {
    pub fn desktop() -> &'static Self {
        let preference = ["SUMMONR_LANGUAGE", "LC_ALL", "LC_MESSAGES", "LANG"]
            .into_iter()
            .filter_map(|key| env::var(key).ok())
            .find(|s| !s.trim().is_empty())
            .unwrap_or_default();
        Self::for_locale(&preference)
    }

    fn for_locale(locale: &str) -> &'static Self {
        match locale
            .trim()
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase()
            .as_str()
        {
            "es" => &ES,
            "fr" => &FR,
            "de" => &DE,
            _ => &EN,
        }
    }

    pub fn state(&self, state: &str) -> &'static str {
        match state {
            "WORKING" => self.working,
            "WAITING FOR YOU" => self.waiting,
            "OFFLINE" => self.offline,
            "CONNECTING" => self.connecting,
            _ => self.idle,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn regional_locales_and_fallback() {
        assert_eq!(
            Reading::for_locale("fr_CA.UTF-8").state("OFFLINE"),
            "hors ligne"
        );
        assert_eq!(Reading::for_locale("ES-mx").state("WORKING"), "en curso");
        assert_eq!(
            Reading::for_locale("C.UTF-8").state("CONNECTING"),
            "connecting"
        );
        assert_eq!(Reading::for_locale("zz").state("IDLE"), EN.idle);
    }
}

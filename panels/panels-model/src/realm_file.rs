use serde::Deserialize;
use std::collections::HashSet;
use std::fmt;
use std::io::ErrorKind;
use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RealmFile {
    #[serde(rename = "realm")]
    pub name: String,
    #[serde(default)]
    pub offices: Vec<Office>,
    #[serde(default)]
    pub adversary: Option<Adversary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Office {
    pub name: String,
    pub twin: String,
    pub familiar: String,
    pub motif: [String; 3],
    #[serde(default)]
    pub accent: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adversary {
    pub name: String,
    pub twin: String,
    #[serde(default)]
    pub familiar: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RealmError {
    pub message: String,
    pub line: Option<usize>,
}

impl RealmError {
    fn new(message: impl Into<String>, line: Option<usize>) -> Self {
        Self {
            message: message.into(),
            line,
        }
    }
}

impl fmt::Display for RealmError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.line {
            Some(line) => write!(f, "line {line}: {}", self.message),
            None => write!(f, "{}", self.message),
        }
    }
}

impl std::error::Error for RealmError {}

pub fn parse_realm(yaml: &str) -> Result<RealmFile, RealmError> {
    let parsed: RealmFile = serde_yaml::from_str(yaml)
        .map_err(|e| RealmError::new(e.to_string(), e.location().map(|loc| loc.line())))?;

    if parsed.name.trim().is_empty() {
        return Err(RealmError::new("`realm` name must not be empty", None));
    }

    let mut seen_names = HashSet::new();
    let mut seen_familiars = HashSet::new();
    for office in &parsed.offices {
        if office.name.trim().is_empty() {
            return Err(RealmError::new("office name must not be empty", None));
        }
        if office.familiar.trim().is_empty() {
            return Err(RealmError::new(
                format!("office `{}` must name a familiar", office.name),
                None,
            ));
        }
        if !seen_names.insert(office.name.as_str()) {
            return Err(RealmError::new(
                format!("duplicate office name `{}`", office.name),
                None,
            ));
        }
        if !seen_familiars.insert(office.familiar.as_str()) {
            return Err(RealmError::new(
                format!(
                    "duplicate familiar `{}` across offices (at `{}`)",
                    office.familiar, office.name
                ),
                None,
            ));
        }
        for (idx, row) in office.motif.iter().enumerate() {
            let count = row.chars().count();
            if count != 7 {
                return Err(RealmError::new(
                    format!(
                        "office `{}` motif row {} has {} characters (expected 7)",
                        office.name,
                        idx + 1,
                        count
                    ),
                    None,
                ));
            }
        }
    }

    if let Some(adv) = &parsed.adversary {
        if adv.name.trim().is_empty() {
            return Err(RealmError::new("adversary name must not be empty", None));
        }
    }

    Ok(parsed)
}

pub fn load_realm(home: &Path) -> Option<Result<RealmFile, RealmError>> {
    let path = home.join("config").join("realm.yaml");
    match std::fs::read_to_string(&path) {
        Ok(text) => Some(parse_realm(&text)),
        Err(e) if e.kind() == ErrorKind::NotFound => None,
        Err(e) => Some(Err(RealmError::new(
            format!("cannot read {}: {e}", path.display()),
            None,
        ))),
    }
}

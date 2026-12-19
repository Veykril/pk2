use std::fmt;
use std::str::FromStr;

use anyhow::{Result, ensure};
use encoding_rs::EUC_KR;
use serde::Deserialize;

/// An absolute, validated archive path, using `/` as the separator.
#[derive(Clone, Debug, Deserialize, serde::Serialize, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[serde(try_from = "String")]
pub struct PathArg(String);

impl Default for PathArg {
    fn default() -> Self {
        Self("/".into())
    }
}

fn component(name: &str) -> Result<&str> {
    ensure!(
        !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0']),
        "invalid archive name {name:?}"
    );
    let (encoded, _, errors) = EUC_KR.encode(name);
    ensure!(!errors && encoded.len() <= 88, "name must fit 88 EUC-KR bytes: {name:?}");
    Ok(name)
}

impl PathArg {
    pub(crate) fn join(&self, name: &str) -> Result<Self> {
        let parent = self.0.trim_end_matches('/');
        let name = component(name)?;
        Ok(Self(format!("{parent}/{name}")))
    }
}

impl TryFrom<String> for PathArg {
    type Error = anyhow::Error;

    fn try_from(mut path: String) -> Result<Self> {
        ensure!(path.starts_with('/'), "expected an absolute archive path: {path:?}");
        if path != "/" {
            if path.ends_with('/') {
                path.pop();
            }
            for name in path[1..].split('/') {
                component(name)?;
            }
        }
        Ok(Self(path))
    }
}

impl FromStr for PathArg {
    type Err = anyhow::Error;

    fn from_str(path: &str) -> Result<Self> {
        path.to_owned().try_into()
    }
}

impl AsRef<str> for PathArg {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PathArg {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

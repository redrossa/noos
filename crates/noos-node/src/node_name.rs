use std::{fmt, str::FromStr};

use crate::{Error, NodeId, Result};

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct NodeName(String);

impl NodeName {
    pub const MAX_LEN: usize = 32;

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    #[must_use]
    pub fn from_hostname(hostname: &str) -> Option<NodeName> {
        let made: String = hostname
            .to_lowercase()
            .chars()
            .map(|ch| {
                if ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-' {
                    ch
                } else {
                    '-'
                }
            })
            .take(Self::MAX_LEN)
            .collect();
        let trimmed = made.trim_matches('-');
        if trimmed.is_empty() {
            return None;
        }
        trimmed.parse().ok()
    }
}

impl FromStr for NodeName {
    type Err = Error;

    fn from_str(input: &str) -> Result<Self, Self::Err> {
        let invalid = || Error::InvalidNodeName {
            input: input.to_owned(),
        };
        let len = input.chars().count();
        if input.is_empty()
            || len > Self::MAX_LEN
            || !input
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
            || input.starts_with('-')
            || input.ends_with('-')
        {
            return Err(invalid());
        }
        Ok(NodeName(input.to_owned()))
    }
}

impl fmt::Display for NodeName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NamedNode {
    pub node: NodeId,
    pub name: NodeName,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_hostname_is_made_a_name_and_a_name_reads_back() {
        assert_eq!(
            NodeName::from_hostname("My_Laptop.local").map(|name| name.to_string()),
            Some("my-laptop-local".to_owned())
        );
        assert_eq!(NodeName::from_hostname("..."), None);

        assert_eq!("forge".parse::<NodeName>().unwrap().as_str(), "forge");
        assert!(matches!(
            "Forge".parse::<NodeName>(),
            Err(Error::InvalidNodeName { input }) if input == "Forge"
        ));
    }
}

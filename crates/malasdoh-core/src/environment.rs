//! What a server is for (production, staging…), shown wherever something is
//! about to happen on it.
//!
//! A connection says it itself, or gets it from its group: servers in
//! "Production / Web" are production without setting anything.

use crate::profile::Profile;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Production,
    Staging,
    Development,
    /// A label of your own.
    Other,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Environment {
    pub label: String,
    pub kind: Kind,
}

/// The labels offered in the connection form.
pub const LABELS: &[&str] = &["Production", "Staging", "Development", "Test"];

/// The kind a word stands for, if it is one of the usual ones.
fn kind_of(word: &str) -> Option<Kind> {
    Some(match word.to_lowercase().as_str() {
        "production" | "prod" | "prd" | "live" => Kind::Production,
        "staging" | "stage" | "stg" | "uat" | "preprod" | "pre-prod" | "pre-production" => Kind::Staging,
        "development" | "dev" | "test" | "testing" | "qa" | "sandbox" | "lab" => Kind::Development,
        _ => return None,
    })
}

impl Environment {
    /// A label set by hand; `None` if it is blank.
    pub fn named(label: &str) -> Option<Self> {
        let label = label.trim();
        (!label.is_empty()).then(|| Self { label: label.into(), kind: kind_of(label).unwrap_or(Kind::Other) })
    }

    /// From a group's name: the first of its parts that is a usual word
    /// ("Shop / prod" is production).
    pub fn of_group(group: &str) -> Option<Self> {
        let kind = group.split(['/', '\\', '·', '|', ' ']).find_map(|part| kind_of(part.trim()))?;
        let label = match kind {
            Kind::Production => "Production",
            Kind::Staging => "Staging",
            Kind::Development | Kind::Other => "Development",
        };
        Some(Self { label: label.into(), kind })
    }

    /// The label where there is little room: "PROD".
    pub fn short(&self) -> String {
        match self.kind {
            Kind::Production => "PROD".into(),
            Kind::Staging => "STAGE".into(),
            Kind::Development if !self.label.to_lowercase().starts_with("test") => "DEV".into(),
            _ => self.label.chars().take(8).collect::<String>().to_uppercase(),
        }
    }
}

impl Profile {
    /// The label set for this connection, or else its group's.
    pub fn environment(&self) -> Option<Environment> {
        match &self.environment {
            Some(label) => Environment::named(label),
            None => Environment::of_group(&self.group),
        }
    }

    /// Mistakes here cost the most.
    pub fn is_production(&self) -> bool {
        self.environment().is_some_and(|e| e.kind == Kind::Production)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn profile(group: &str, set: Option<&str>) -> Profile {
        Profile { group: group.into(), environment: set.map(Into::into), ..Default::default() }
    }

    #[test]
    fn comes_from_the_group_unless_set() {
        assert!(profile("Production", None).is_production());
        assert!(profile("Shop / prod", None).is_production());
        assert_eq!(profile("Staging", None).environment().unwrap().kind, Kind::Staging);
        assert_eq!(profile("Home", None).environment(), None);
        // Whole words only.
        assert_eq!(profile("Products", None).environment(), None);
        // "None" set by hand wins over the group.
        assert_eq!(profile("Production", Some("")).environment(), None);
        assert!(profile("Home", Some("Live")).is_production());
        assert!(!profile("Production", Some("Test")).is_production());
        // Not production, though it has the word in it.
        assert!(!profile("pre-prod", None).is_production());
    }

    #[test]
    fn short_labels() {
        let short = |l: &str| Environment::named(l).unwrap().short();
        assert_eq!(short("Production"), "PROD");
        assert_eq!(short("Development"), "DEV");
        assert_eq!(short("Test"), "TEST");
        assert_eq!(short("Customer A"), "CUSTOMER");
    }

    #[test]
    fn an_old_file_has_none_and_a_set_one_is_kept() {
        let p: Profile = toml::from_str("host = \"a\"\ngroup = \"x\"\n").unwrap();
        assert_eq!(p.environment, None);
        assert!(!toml::to_string(&p).unwrap().contains("environment"));
        let p = profile("x", Some(""));
        let back: Profile = toml::from_str(&toml::to_string(&p).unwrap()).unwrap();
        assert_eq!(back.environment, Some(String::new()));
    }
}

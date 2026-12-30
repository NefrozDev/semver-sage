use std::{fmt, str::FromStr};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Framework {
    Angular,
    React,
    Vue,
    Node,
    Express,
    NestJs,
    NextJs,
    Nuxt,
    Svelte,
    TypeScript,
}

/// A way a framework can be named in a question.
pub struct Alias {
    pub pattern: &'static str,
    /// Only match this exact casing (e.g. "Node" but not "node" in "DOM node").
    pub case_sensitive: bool,
    /// Only match when directly followed by a version (e.g. "next 14").
    pub needs_version: bool,
}

const fn any(pattern: &'static str) -> Alias {
    Alias { pattern, case_sensitive: false, needs_version: false }
}
const fn cased(pattern: &'static str) -> Alias {
    Alias { pattern, case_sensitive: true, needs_version: false }
}
const fn versioned(pattern: &'static str) -> Alias {
    Alias { pattern, case_sensitive: false, needs_version: true }
}

impl Framework {
    pub const ALL: [Framework; 10] = [
        Self::Angular,
        Self::React,
        Self::Vue,
        Self::Node,
        Self::Express,
        Self::NestJs,
        Self::NextJs,
        Self::Nuxt,
        Self::Svelte,
        Self::TypeScript,
    ];

    /// The id used in requests, the database and the command line.
    pub const fn id(self) -> &'static str {
        match self {
            Self::Angular => "angular",
            Self::React => "react",
            Self::Vue => "vue",
            Self::Node => "node",
            Self::Express => "express",
            Self::NestJs => "nestjs",
            Self::NextJs => "nextjs",
            Self::Nuxt => "nuxt",
            Self::Svelte => "svelte",
            Self::TypeScript => "typescript",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::Angular => "Angular",
            Self::React => "React",
            Self::Vue => "Vue",
            Self::Node => "Node.js",
            Self::Express => "Express",
            Self::NestJs => "NestJS",
            Self::NextJs => "Next.js",
            Self::Nuxt => "Nuxt",
            Self::Svelte => "Svelte",
            Self::TypeScript => "TypeScript",
        }
    }

    pub(crate) const fn aliases(self) -> &'static [Alias] {
        match self {
            // Not "angular.js" / "AngularJS": that's the separate 1.x framework.
            Self::Angular => const { &[any(r"angular(?!\.?js)")] },
            Self::React => const { &[any(r"react\.?js"), cased("React"), versioned("react")] },
            Self::Vue => const { &[any(r"vue(?:\.?js)?")] },
            // io.js 1–3 merged back into Node and is indexed as Node 1–3.
            Self::Node => const { &[any(r"node\.?js"), cased("Node"), versioned("node"), any(r"io\.?js")] },
            Self::Express => const { &[any(r"express\.?js"), cased("Express"), versioned("express")] },
            Self::NestJs => const { &[any(r"nest\.?js"), cased("Nest")] },
            Self::NextJs => const { &[any(r"next\.?js"), versioned("next")] },
            Self::Nuxt => const { &[any(r"nuxt(?:\.?js)?")] },
            // "SvelteKit" is a different framework: aliases need a word boundary after them.
            Self::Svelte => const { &[any("svelte")] },
            Self::TypeScript => const { &[any("typescript"), cased("TS")] },
        }
    }
}

impl fmt::Display for Framework {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.id())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnknownFramework(pub String);

impl fmt::Display for UnknownFramework {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "unknown framework: {}", self.0)
    }
}

impl std::error::Error for UnknownFramework {}

impl FromStr for Framework {
    type Err = UnknownFramework;

    fn from_str(id: &str) -> Result<Self, Self::Err> {
        Self::ALL.into_iter().find(|f| f.id() == id).ok_or_else(|| UnknownFramework(id.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_match_their_json_form() {
        for framework in Framework::ALL {
            assert_eq!(serde_json::to_value(framework).unwrap(), framework.id());
            assert_eq!(framework.id().parse(), Ok(framework));
        }
        assert!("cobol".parse::<Framework>().is_err());
    }
}

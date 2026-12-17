//! Saved connections, read from a TOML file.

use serde::Deserialize;
use std::fmt;
use std::path::Path;

/// The database engines layers can talk to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[serde(alias = "postgresql", alias = "pg")]
    Postgres,
    #[serde(alias = "mariadb")]
    Mysql,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgres => "PostgreSQL",
            Engine::Mysql => "MySQL / MariaDB",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Engine::Postgres => 5432,
            Engine::Mysql => 3306,
        }
    }

    pub fn parse(s: &str) -> Option<Engine> {
        match s {
            "postgres" | "postgresql" | "pg" => Some(Engine::Postgres),
            "mysql" | "mariadb" => Some(Engine::Mysql),
            _ => None,
        }
    }
}

/// One database server to connect to.
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConnConfig {
    pub name: String,
    pub engine: Engine,
    #[serde(default = "default_host")]
    pub host: String,
    pub port: Option<u16>,
    pub user: String,
    #[serde(default)]
    pub password: String,
    /// Default database. PostgreSQL connects to `postgres` when it is not set.
    pub database: Option<String>,
}

fn default_host() -> String {
    "127.0.0.1".to_string()
}

impl ConnConfig {
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(self.engine.default_port())
    }
}

// Never print the password, not even in debug output.
impl fmt::Debug for ConnConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ConnConfig")
            .field("name", &self.name)
            .field("engine", &self.engine)
            .field("host", &self.host)
            .field("port", &self.port)
            .field("user", &self.user)
            .field("password", &"<redacted>")
            .field("database", &self.database)
            .finish()
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default, rename = "connection")]
    connections: Vec<ConnConfig>,
}

/// Parse a config file's text.
pub fn parse(text: &str) -> Result<Vec<ConnConfig>, String> {
    let file: FileConfig = toml::from_str(text).map_err(|e| e.to_string())?;
    let mut seen = std::collections::HashSet::new();
    for c in &file.connections {
        if c.name.trim().is_empty() {
            return Err("a connection has an empty name".into());
        }
        if c.name.starts_with('~') {
            return Err(format!(
                "connection name {:?} must not start with '~'",
                c.name
            ));
        }
        if !seen.insert(c.name.clone()) {
            return Err(format!("duplicate connection name {:?}", c.name));
        }
    }
    Ok(file.connections)
}

/// Load a config file. Returns the connections and any warnings to print.
pub fn load(path: &Path) -> Result<(Vec<ConnConfig>, Vec<String>), String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read {}: {e}", path.display()))?;
    let conns = parse(&text).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut warnings = Vec::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if let Ok(meta) = std::fs::metadata(path)
            && meta.permissions().mode() & 0o077 != 0
        {
            warnings.push(format!(
                "{} is readable by other users; it holds passwords, so run: chmod 600 {}",
                path.display(),
                path.display()
            ));
        }
    }
    Ok((conns, warnings))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_connections() {
        let conns = parse(
            r#"
            [[connection]]
            name = "a"
            engine = "postgres"
            user = "u"
            password = "p"

            [[connection]]
            name = "b"
            engine = "mariadb"
            host = "db"
            port = 3307
            user = "u"
            database = "x"
            "#,
        )
        .unwrap();
        assert_eq!(conns.len(), 2);
        assert_eq!(conns[0].port(), 5432);
        assert_eq!(conns[0].host, "127.0.0.1");
        assert_eq!(conns[1].engine, Engine::Mysql);
        assert_eq!(conns[1].port(), 3307);
    }

    #[test]
    fn rejects_duplicates() {
        let err = parse(
            "[[connection]]\nname='a'\nengine='pg'\nuser='u'\n[[connection]]\nname='a'\nengine='pg'\nuser='u'\n",
        )
        .unwrap_err();
        assert!(err.contains("duplicate"));
    }

    #[test]
    fn debug_hides_password() {
        let c = &parse("[[connection]]\nname='a'\nengine='pg'\nuser='u'\npassword='hunter2'\n")
            .unwrap()[0];
        assert!(!format!("{c:?}").contains("hunter2"));
    }
}

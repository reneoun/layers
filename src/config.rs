//! Saved connections, read from a TOML file.

use serde::Deserialize;
use std::fmt;
use std::path::{Path, PathBuf};

/// The database engines layers can talk to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Engine {
    #[serde(alias = "postgresql", alias = "pg")]
    Postgres,
    #[serde(alias = "mariadb")]
    Mysql,
    /// A local database file.
    #[serde(alias = "sqlite3")]
    Sqlite,
}

impl Engine {
    pub fn label(self) -> &'static str {
        match self {
            Engine::Postgres => "PostgreSQL",
            Engine::Mysql => "MySQL / MariaDB",
            Engine::Sqlite => "SQLite",
        }
    }

    pub fn default_port(self) -> u16 {
        match self {
            Engine::Postgres => 5432,
            Engine::Mysql => 3306,
            Engine::Sqlite => 0,
        }
    }

    pub fn parse(s: &str) -> Option<Engine> {
        match s {
            "postgres" | "postgresql" | "pg" => Some(Engine::Postgres),
            "mysql" | "mariadb" => Some(Engine::Mysql),
            "sqlite" | "sqlite3" => Some(Engine::Sqlite),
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
    /// Server address; empty means `127.0.0.1`. Not used by SQLite.
    #[serde(default)]
    pub host: String,
    pub port: Option<u16>,
    /// Required for PostgreSQL and MySQL; not used by SQLite.
    #[serde(default)]
    pub user: String,
    #[serde(default)]
    pub password: String,
    /// Default database. PostgreSQL connects to `postgres` when it is not set.
    pub database: Option<String>,
    /// SQLite: absolute path of the database file.
    pub path: Option<PathBuf>,
    /// SQLite: create the file when it does not exist. Off by default, so a
    /// mistyped path is an error instead of a new empty database.
    #[serde(default)]
    pub create: bool,
    /// SQLite: open the file read-only.
    #[serde(default)]
    pub read_only: bool,
    /// Absolute folders image paths in cells may point into. Absent or empty
    /// turns local image previews off for this connection.
    #[serde(default)]
    pub image_roots: Vec<PathBuf>,
    /// Show `http(s)` image URLs in cells as pictures. The browser then
    /// fetches them straight from the host named in the URL.
    #[serde(default)]
    pub show_remote_images: bool,
}

impl ConnConfig {
    pub fn port(&self) -> u16 {
        self.port.unwrap_or(self.engine.default_port())
    }

    pub fn host(&self) -> &str {
        if self.host.is_empty() {
            "127.0.0.1"
        } else {
            &self.host
        }
    }

    /// A SQLite connection to `path`, for code that builds one by hand.
    pub fn sqlite(name: &str, path: impl Into<PathBuf>) -> ConnConfig {
        ConnConfig {
            name: name.to_string(),
            engine: Engine::Sqlite,
            host: String::new(),
            port: None,
            user: String::new(),
            password: String::new(),
            database: None,
            path: Some(path.into()),
            create: false,
            read_only: false,
            image_roots: Vec::new(),
            show_remote_images: false,
        }
    }

    /// Check the keys that belong to the engine. Messages name keys, never values.
    fn validate(&self) -> Result<(), String> {
        let who = format!("connection {:?}", self.name);
        for (i, root) in self.image_roots.iter().enumerate() {
            if !root.is_absolute() {
                return Err(format!("{who}: image_roots[{i}] must be an absolute path"));
            }
            if !root.exists() {
                return Err(format!("{who}: image_roots[{i}] does not exist"));
            }
            if !root.is_dir() {
                return Err(format!("{who}: image_roots[{i}] is not a directory"));
            }
        }
        if self.engine != Engine::Sqlite {
            for (key, set) in [
                ("path", self.path.is_some()),
                ("create", self.create),
                ("read_only", self.read_only),
            ] {
                if set {
                    return Err(format!("{who}: {key} only applies to engine = \"sqlite\""));
                }
            }
            if self.user.is_empty() {
                return Err(format!("{who}: user is required"));
            }
            return Ok(());
        }
        for (key, set) in [
            ("host", !self.host.is_empty()),
            ("port", self.port.is_some()),
            ("user", !self.user.is_empty()),
            ("password", !self.password.is_empty()),
            ("database", self.database.is_some()),
        ] {
            if set {
                return Err(format!(
                    "{who}: {key} does not apply to engine = \"sqlite\"; use path"
                ));
            }
        }
        let Some(path) = &self.path else {
            return Err(format!(
                "{who}: engine = \"sqlite\" needs path = \"/absolute/path/to/file.db\""
            ));
        };
        if !path.is_absolute() {
            return Err(format!(
                "{who}: path must be absolute, because it would depend on where layers was started"
            ));
        }
        if self.create && self.read_only {
            return Err(format!("{who}: create and read_only cannot both be true"));
        }
        if path.is_dir() {
            return Err(format!("{who}: path {} is a directory", path.display()));
        }
        if !self.create && !path.exists() {
            return Err(format!(
                "{who}: {} does not exist. Fix the path, or set create = true to make a new database",
                path.display()
            ));
        }
        Ok(())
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
            .field("path", &self.path)
            .field("create", &self.create)
            .field("read_only", &self.read_only)
            .field("image_roots", &self.image_roots)
            .field("show_remote_images", &self.show_remote_images)
            .finish()
    }
}

#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct FileConfig {
    #[serde(default, rename = "connection")]
    connections: Vec<ConnConfig>,
}

/// Say where the file is wrong without quoting it: the TOML library's own
/// text shows the source line, which can hold a password.
fn describe(text: &str, e: &toml::de::Error) -> String {
    let Some(span) = e.span() else {
        return e.message().to_string();
    };
    let at = text.get(..span.start).unwrap_or("").matches('\n').count();
    let line = text.lines().nth(at).unwrap_or("");
    let reason = if line.to_lowercase().contains("password") {
        "the password is not valid TOML text. Put it in single quotes: password = '...'"
    } else {
        e.message()
    };
    format!("line {}: {reason}", at + 1)
}

/// Parse a config file's text.
pub fn parse(text: &str) -> Result<Vec<ConnConfig>, String> {
    let file: FileConfig = toml::from_str(text).map_err(|e| describe(text, &e))?;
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
        c.validate()?;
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
        assert_eq!(conns[0].host(), "127.0.0.1");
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
    fn errors_never_show_the_password() {
        for bad in [
            r#""se\cret99""#,
            "secret99",
            "99secret",
            "9999",
            r#""se"cret99""#,
        ] {
            let text = format!("[[connection]]\nname = 'a'\npassword = {bad}\nuser = 'u'\n");
            let e = parse(&text).unwrap_err();
            assert!(e.starts_with("line 3: the password"), "{e}");
            assert!(!e.contains("cret") && !e.contains("99"), "{e}");
        }
        let e = parse("[[connection]]\nname = 'a'\nengin = 'mysql'\npassword = 'hunter2'\n");
        let e = e.unwrap_err();
        assert!(e.contains("line 3") && e.contains("engin"), "{e}");
        assert!(!e.contains("hunter2"), "{e}");
    }

    fn sqlite_block(extra: &str) -> String {
        format!("[[connection]]\nname = 'f'\nengine = 'sqlite'\n{extra}\n")
    }

    #[test]
    fn parses_sqlite_connections() {
        let file = std::env::temp_dir().join(format!("layers-cfg-{}.db", std::process::id()));
        std::fs::write(&file, b"").unwrap();
        let p = file.display();
        let c = &parse(&sqlite_block(&format!("path = '{p}'\nread_only = true"))).unwrap()[0];
        assert_eq!(c.engine, Engine::Sqlite);
        assert_eq!(c.path.as_deref(), Some(file.as_path()));
        assert!(c.read_only && !c.create);
        // A directory is not a database.
        let dir = std::env::temp_dir();
        let e = parse(&sqlite_block(&format!("path = '{}'", dir.display()))).unwrap_err();
        assert!(e.contains("is a directory"), "{e}");
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn rejects_bad_sqlite_connections() {
        let abs = std::env::temp_dir().join("layers-cfg-missing.db");
        let abs = abs.display();
        for (extra, expect) in [
            ("", "needs path"),
            ("path = 'relative/file.db'", "must be absolute"),
            (&format!("path = '{abs}'"), "does not exist"),
            (
                &format!("path = '{abs}'\ncreate = true\nread_only = true"),
                "cannot both be true",
            ),
            (
                &format!("path = '{abs}'\ncreate = true\nuser = 'u'"),
                "user does not apply",
            ),
            (
                &format!("path = '{abs}'\ncreate = true\nhost = 'h'"),
                "host does not apply",
            ),
            (
                &format!("path = '{abs}'\ncreate = true\npassword = 'hunter2'"),
                "password does not apply",
            ),
        ] {
            let e = parse(&sqlite_block(extra)).unwrap_err();
            assert!(e.contains(expect), "{extra}: {e}");
            assert!(!e.contains("hunter2"), "{e}");
        }
        // The file keys belong to SQLite only; servers still need a user.
        for extra in ["path = '/x'", "create = true", "read_only = true"] {
            let text = format!("[[connection]]\nname='a'\nengine='pg'\nuser='u'\n{extra}\n");
            assert!(
                parse(&text).unwrap_err().contains("only applies"),
                "{extra}"
            );
        }
        let e = parse("[[connection]]\nname='a'\nengine='mysql'\n").unwrap_err();
        assert!(e.contains("user is required"), "{e}");
    }

    #[test]
    fn parses_image_settings() {
        let dir = std::env::temp_dir();
        let d = dir.display();
        let c = &parse(&sqlite_block(&format!(
            "path = '/x'\ncreate = true\nimage_roots = ['{d}']\nshow_remote_images = true"
        )))
        .unwrap()[0];
        assert_eq!(c.image_roots, vec![dir.clone()]);
        assert!(c.show_remote_images);
        // Off unless asked for, for every engine.
        let c = &parse("[[connection]]\nname='a'\nengine='pg'\nuser='u'\n").unwrap()[0];
        assert!(c.image_roots.is_empty() && !c.show_remote_images);
        let file = std::env::temp_dir().join(format!("layers-img-cfg-{}", std::process::id()));
        std::fs::write(&file, b"x").unwrap();
        let missing = dir.join("layers-no-such-dir-xyz");
        for (value, expect) in [
            (
                "'relative/dir'".to_string(),
                "image_roots[0] must be an absolute",
            ),
            (
                format!("'{}'", missing.display()),
                "image_roots[0] does not exist",
            ),
            (
                format!("'{d}', '{}'", file.display()),
                "image_roots[1] is not a directory",
            ),
        ] {
            let text = format!(
                "[[connection]]\nname='a'\nengine='pg'\nuser='u'\npassword='hunter2'\nimage_roots = [{value}]\n"
            );
            let e = parse(&text).unwrap_err();
            assert!(e.contains(expect), "{value}: {e}");
            assert!(!e.contains("hunter2"), "{e}");
        }
        std::fs::remove_file(&file).unwrap();
    }

    #[test]
    fn debug_hides_password() {
        let c = &parse("[[connection]]\nname='a'\nengine='pg'\nuser='u'\npassword='hunter2'\n")
            .unwrap()[0];
        assert!(!format!("{c:?}").contains("hunter2"));
    }
}

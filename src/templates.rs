//! Templates are files: `<name>/subject.txt`, `<name>/body.html` and an
//! optional `<name>/body.txt`. They are read for every request, so an edited
//! template works at once.
//!
//! Each project keeps its templates in its own folder, one level deep:
//! `templates/<project>/<template>/`, named `"<project>/<template>"`
//! (e.g. `laundry/order_ready`). Older templates directly in `templates/`
//! keep their plain names. `layouts/` holds shared layouts, not templates.

use std::path::{Path, PathBuf};

use minijinja::{Environment, ErrorKind, UndefinedBehavior, path_loader};
use serde_json::{Map, Value};

#[derive(Debug, PartialEq)]
pub enum TemplateError {
    NotFound(String),
    /// The caller's values do not fit the template.
    BadData(String),
    /// The template file itself is wrong.
    Broken(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rendered {
    pub subject: String,
    pub html: String,
    pub text: Option<String>,
}

#[derive(Clone)]
pub struct Templates {
    dir: PathBuf,
}

/// One template, loaded once and rendered for many recipients.
pub struct Loaded {
    env: Environment<'static>,
    name: String,
    has_text: bool,
}

impl Templates {
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        Self { dir: dir.into() }
    }

    pub fn load(&self, name: &str) -> Result<Loaded, TemplateError> {
        if !is_template(&self.dir, name) {
            return Err(TemplateError::NotFound(name.chars().take(100).collect()));
        }
        let mut env = Environment::new();
        env.set_loader(path_loader(&self.dir));
        // A missing value is an error, but `{% if value %}` may test for it.
        env.set_undefined_behavior(UndefinedBehavior::SemiStrict);
        env.set_debug(true);
        Ok(Loaded {
            env,
            name: name.to_string(),
            has_text: self.dir.join(name).join("body.txt").is_file(),
        })
    }

    /// Every template name: plain ones and `"<project>/<template>"`.
    pub fn list(&self) -> std::io::Result<Vec<String>> {
        let mut found = vec![];
        for top in folders(&self.dir)? {
            if is_template(&self.dir, &top) {
                found.push(top);
            } else if top != "layouts" {
                for inner in folders(&self.dir.join(&top)).unwrap_or_default() {
                    let name = format!("{top}/{inner}");
                    if is_template(&self.dir, &name) {
                        found.push(name);
                    }
                }
            }
        }
        found.sort();
        Ok(found)
    }
}

fn folders(dir: &Path) -> std::io::Result<Vec<String>> {
    Ok(std::fs::read_dir(dir)?
        .filter_map(|e| {
            let e = e.ok()?;
            e.file_type().ok()?.is_dir().then_some(())?;
            e.file_name().into_string().ok()
        })
        .collect())
}

/// One part of a name: letters, digits, `-` and `_`.
fn is_part(p: &str) -> bool {
    !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The name check comes first: it is what stops `../` reading other files.
/// A name is `template` or `project/template`; `layouts` is never a project.
fn is_template(dir: &Path, name: &str) -> bool {
    let parts: Vec<&str> = name.split('/').collect();
    !name.is_empty()
        && name.len() <= 100
        && parts.len() <= 2
        && parts.iter().all(|p| is_part(p))
        && !(parts.len() == 2 && parts[0] == "layouts")
        && dir.join(name).join("subject.txt").is_file()
        && dir.join(name).join("body.html").is_file()
}

impl Loaded {
    pub fn render(&self, data: &Map<String, Value>) -> Result<Rendered, TemplateError> {
        // A subject is one line, whatever the values contain.
        let subject = self
            .part("subject.txt", data)?
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|w| !w.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        if subject.is_empty() {
            return Err(TemplateError::BadData("the subject is empty".into()));
        }
        Ok(Rendered {
            subject,
            html: self.part("body.html", data)?,
            text: self.has_text.then(|| self.part("body.txt", data)).transpose()?,
        })
    }

    fn part(&self, file: &str, data: &Map<String, Value>) -> Result<String, TemplateError> {
        self.env
            .get_template(&format!("{}/{file}", self.name))
            .and_then(|t| t.render(data))
            .map_err(|e| explain(&e))
    }
}

fn explain(error: &minijinja::Error) -> TemplateError {
    // An error inside an included or parent template is wrapped; use the cause.
    let mut cause = error;
    while let Some(inner) =
        std::error::Error::source(cause).and_then(|s| s.downcast_ref::<minijinja::Error>())
    {
        cause = inner;
    }
    let place = format!(
        "{} line {}",
        cause.name().unwrap_or("template"),
        cause.line().unwrap_or(0)
    );
    match cause.kind() {
        ErrorKind::UndefinedError => {
            let expression = cause
                .range()
                .and_then(|r| cause.template_source()?.get(r))
                .map(|s| s.trim_matches(|c: char| c.is_whitespace() || "{}%-".contains(c)));
            TemplateError::BadData(match expression {
                Some(x) if !x.is_empty() => format!("missing value '{x}' ({place})"),
                _ => format!("missing value ({place})"),
            })
        }
        ErrorKind::InvalidOperation | ErrorKind::BadSerialization => TemplateError::BadData(
            format!("{} ({place})", cause.detail().unwrap_or("a value has the wrong type")),
        ),
        _ => TemplateError::Broken(format!("{cause} ({place})")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn render(name: &str, data: Value) -> Result<Rendered, TemplateError> {
        Templates::new("templates").load(name)?.render(data.as_object().unwrap())
    }

    #[test]
    fn values_are_filled_in_and_optional_parts_follow_them() {
        let r = render("welcome", json!({"name": "Asha", "company": "iBOS"})).unwrap();
        assert_eq!(r.subject, "Welcome to iBOS, Asha!");
        assert!(r.html.contains("Hi Asha,") && r.html.contains("<!DOCTYPE html>"));
        assert!(!r.html.contains("Sign in"));
        assert!(r.text.unwrap().contains("Hi Asha,"));
        let r = render("welcome", json!({"name": "A", "company": "B", "login_url": "https://x.test"})).unwrap();
        assert!(r.html.contains("Sign in"));
    }

    #[test]
    fn a_loop_prints_every_item() {
        let r = render("invoice", json!({
            "invoice_no": "7", "name": "A", "company": "B", "total": "30",
            "items": [{"name": "Shirt", "qty": 2, "price": "20"}, {"name": "Tie", "qty": 1, "price": "10"}]
        })).unwrap();
        assert!(r.html.contains("Shirt") && r.html.contains("Tie"));
        assert_eq!(r.text, None);
    }

    #[test]
    fn a_missing_value_is_named() {
        let Err(TemplateError::BadData(m)) = render("welcome", json!({"company": "B"})) else { panic!() };
        assert!(m.contains("'name'") && m.contains("welcome/subject.txt"), "{m}");
        let Err(TemplateError::BadData(m)) = render("invoice", json!({
            "invoice_no": "7", "name": "A", "company": "B", "total": "1", "items": [{"name": "S", "qty": 1}]
        })) else { panic!() };
        assert!(m.contains("item.price"), "{m}");
    }

    #[test]
    fn html_is_escaped_but_text_is_not() {
        let r = render("welcome", json!({"name": "<b>A & B</b>", "company": "C"})).unwrap();
        assert!(!r.html.contains("<b>A"));
        assert!(r.text.unwrap().contains("<b>A & B</b>"));
        assert!(r.subject.contains("A & B"));
    }

    #[test]
    fn a_value_cannot_add_a_header_line() {
        let r = render("welcome", json!({"name": "A\r\nBcc: x@y.z", "company": "C"})).unwrap();
        assert_eq!(r.subject, "Welcome to C, A Bcc: x@y.z!");
    }

    #[test]
    fn only_real_template_names_load() {
        for name in [
            "", "..", "../templates/welcome", "welcome/", "layouts", "nope", "/etc",
            "laundry", "laundry/", "/laundry/order_ready", "laundry//order_ready",
            "laundry/../welcome", "a/b/c", "layouts/base.html", "laundry/order_ready/",
        ] {
            assert!(matches!(render(name, json!({})), Err(TemplateError::NotFound(_))), "{name}");
        }
        let all = Templates::new("templates").list().unwrap();
        assert!(all.contains(&"invoice".to_string()) && all.contains(&"welcome".to_string()));
        assert!(all.contains(&"laundry/order_ready".to_string()), "{all:?}");
        assert!(!all.iter().any(|n| n.starts_with("layouts") || n == "laundry"), "{all:?}");
    }

    #[test]
    fn a_project_folder_template_renders() {
        let r = render("laundry/signin_code", json!({"code": "123456", "minutes": 10})).unwrap();
        assert_eq!(r.subject, "Your sign-in code: 123456");
        assert!(r.html.contains("<!DOCTYPE html>") && r.text.unwrap().contains("123456"));
    }
}

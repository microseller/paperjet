//! Templates are files: `<name>/subject.txt`, `<name>/body.html` and an
//! optional `<name>/body.txt`. They are read for every request, so an edited
//! template works at once.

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

    pub fn list(&self) -> std::io::Result<Vec<String>> {
        let mut found: Vec<String> = std::fs::read_dir(&self.dir)?
            .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
            .filter(|name| is_template(&self.dir, name))
            .collect();
        found.sort();
        Ok(found)
    }
}

/// The name check comes first: it is what stops `../` reading other files.
fn is_template(dir: &Path, name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 100
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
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
        for name in ["", "..", "../templates/welcome", "welcome/", "layouts", "nope", "/etc"] {
            assert!(matches!(render(name, json!({})), Err(TemplateError::NotFound(_))), "{name}");
        }
        assert_eq!(Templates::new("templates").list().unwrap(), ["invoice", "welcome"]);
    }
}

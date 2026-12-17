//! Requests an MCP server relays through the provider: open a browser step, or fill a flat form.
//!
//! Provider JSON and field-name translation live in Infrastructure. Everything here is what the
//! card needs to show, validate and answer.

use std::collections::BTreeMap;

use chrono::{DateTime, NaiveDate};
use url::Url;

/// A step the server wants done in the user's browser. Only the message is server prose.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct LinkRequest {
    pub server: String,
    pub message: String,
    pub url: String,
    /// Host and any non-default port, as shown to the user.
    pub host: String,
    /// The server's own ID for the step, separate from the provider's request ID.
    pub elicitation_id: Option<String>,
}

impl LinkRequest {
    /// Only absolute HTTPS links with a host and no embedded credentials can be opened.
    pub fn new(
        server: String,
        message: String,
        url: &str,
        elicitation_id: Option<String>,
    ) -> Result<Self, &'static str> {
        let parsed = Url::parse(url).map_err(|_| "the sign-in link is not a valid address")?;
        let host = parsed.host_str().filter(|host| !host.is_empty());
        let (Some(host), "https", "", None) =
            (host, parsed.scheme(), parsed.username(), parsed.password())
        else {
            return Err("the link is not a plain HTTPS address");
        };
        let host = match parsed.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        };
        Ok(Self {
            server,
            message,
            url: parsed.into(),
            host,
            elicitation_id,
        })
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct FormRequest {
    pub server: String,
    pub message: String,
    pub fields: Vec<FormField>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct FormField {
    /// The key the reply uses.
    pub key: String,
    pub title: String,
    pub description: Option<String>,
    pub required: bool,
    pub kind: FieldKind,
    /// A valid default, in the same raw form the card edits. Empty when there is none.
    pub default: Vec<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TextFormat {
    Email,
    Uri,
    Date,
    DateTime,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Choice {
    pub value: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum FieldKind {
    Text {
        min_length: Option<usize>,
        max_length: Option<usize>,
        format: Option<TextFormat>,
    },
    Integer {
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
    Number {
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
    Boolean,
    Choice(Vec<Choice>),
    Choices {
        options: Vec<Choice>,
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
}

// Bounds are finite when parsed, so they always equal themselves.
impl Eq for FieldKind {}
impl Eq for FormField {}
impl Eq for FieldValue {}
impl Eq for ElicitationReply {}

/// A typed answer. An unset optional field has no value at all, so it is never confused with
/// `false`, zero or an empty string.
#[derive(Clone, Debug, PartialEq)]
pub enum FieldValue {
    Text(String),
    Integer(i64),
    Number(f64),
    Boolean(bool),
    List(Vec<String>),
}

impl FormField {
    /// Check what the card holds for this field. The card keeps text as typed, a boolean as
    /// `true` or `false`, and choices as their original values. An empty `raw` is unset.
    pub fn value(&self, raw: &[String]) -> Result<Option<FieldValue>, String> {
        if raw.is_empty() {
            return if self.required {
                Err("Required".into())
            } else {
                Ok(None)
            };
        }
        let single = || match raw {
            [one] => Ok(one.as_str()),
            _ => Err("Choose one value".to_owned()),
        };
        let value = match &self.kind {
            FieldKind::Text {
                min_length,
                max_length,
                format,
            } => {
                let text = single()?;
                let length = text.chars().count();
                if min_length.is_some_and(|min| length < min) {
                    return Err(format!("Use at least {} characters", min_length.unwrap()));
                }
                if max_length.is_some_and(|max| length > max) {
                    return Err(format!("Use at most {} characters", max_length.unwrap()));
                }
                if let Some(format) = format
                    && !format.accepts(text)
                {
                    return Err(format.hint().into());
                }
                FieldValue::Text(text.to_owned())
            }
            FieldKind::Integer { minimum, maximum } => {
                let number: i64 = single()?
                    .trim()
                    .parse()
                    .map_err(|_| "Enter a whole number".to_owned())?;
                if minimum.is_some_and(|min| number < min) {
                    return Err(format!("Must be at least {}", minimum.unwrap()));
                }
                if maximum.is_some_and(|max| number > max) {
                    return Err(format!("Must be at most {}", maximum.unwrap()));
                }
                FieldValue::Integer(number)
            }
            FieldKind::Number { minimum, maximum } => {
                let number: f64 = single()?
                    .trim()
                    .parse()
                    .ok()
                    .filter(|number: &f64| number.is_finite())
                    .ok_or_else(|| "Enter a number".to_owned())?;
                if minimum.is_some_and(|min| number < min) {
                    return Err(format!("Must be at least {}", minimum.unwrap()));
                }
                if maximum.is_some_and(|max| number > max) {
                    return Err(format!("Must be at most {}", maximum.unwrap()));
                }
                FieldValue::Number(number)
            }
            FieldKind::Boolean => match single()? {
                "true" => FieldValue::Boolean(true),
                "false" => FieldValue::Boolean(false),
                _ => return Err("Choose Yes or No".into()),
            },
            FieldKind::Choice(options) => {
                let value = single()?;
                if !options.iter().any(|option| option.value == value) {
                    return Err("Choose one of the options".into());
                }
                FieldValue::Text(value.to_owned())
            }
            FieldKind::Choices {
                options,
                min_items,
                max_items,
            } => {
                let unique = raw
                    .iter()
                    .enumerate()
                    .all(|(index, value)| !raw[..index].contains(value));
                if !unique
                    || !raw
                        .iter()
                        .all(|value| options.iter().any(|option| option.value == *value))
                {
                    return Err("Choose from the options".into());
                }
                if min_items.is_some_and(|min| raw.len() < min) {
                    return Err(format!("Choose at least {}", min_items.unwrap()));
                }
                if max_items.is_some_and(|max| raw.len() > max) {
                    return Err(format!("Choose at most {}", max_items.unwrap()));
                }
                FieldValue::List(raw.to_vec())
            }
        };
        Ok(Some(value))
    }
}

impl TextFormat {
    fn accepts(self, text: &str) -> bool {
        match self {
            Self::Email => text.split_once('@').is_some_and(|(name, domain)| {
                !name.is_empty()
                    && domain.contains('.')
                    && !domain.starts_with('.')
                    && !domain.ends_with('.')
                    && !text.contains(char::is_whitespace)
                    && !domain.contains('@')
            }),
            Self::Uri => Url::parse(text).is_ok(),
            Self::Date => NaiveDate::parse_from_str(text, "%Y-%m-%d").is_ok() && text.len() == 10,
            Self::DateTime => DateTime::parse_from_rfc3339(text).is_ok(),
        }
    }

    fn hint(self) -> &'static str {
        match self {
            Self::Email => "Enter an email address",
            Self::Uri => "Enter a full address, such as https://example.com",
            Self::Date => "Use YYYY-MM-DD",
            Self::DateTime => "Use a date and time like 2030-01-31T09:30:00Z",
        }
    }
}

/// Longest label that fits an action button.
const ACTION_LABEL_LIMIT: usize = 24;

impl FormRequest {
    /// Every field's answer, or each failing field's message. Unset optional fields are left
    /// out of the reply.
    pub fn collect(
        &self,
        raw: &BTreeMap<String, Vec<String>>,
    ) -> Result<BTreeMap<String, FieldValue>, BTreeMap<String, String>> {
        let mut values = BTreeMap::new();
        let mut errors = BTreeMap::new();
        for field in &self.fields {
            let held = raw.get(&field.key).map_or(&[][..], Vec::as_slice);
            match field.value(held) {
                Ok(Some(value)) => {
                    values.insert(field.key.clone(), value);
                }
                Ok(None) => {}
                Err(message) => {
                    errors.insert(field.key.clone(), message);
                }
            }
        }
        if errors.is_empty() {
            Ok(values)
        } else {
            Err(errors)
        }
    }

    /// The single required choice that is shown as action buttons, when it fits: nothing else
    /// to fill in and two or three short, distinct options. Any default is ignored there, so
    /// the user always picks and then confirms.
    pub fn action_field(&self) -> Option<&FormField> {
        let [field] = self.fields.as_slice() else {
            return None;
        };
        let FieldKind::Choice(options) = &field.kind else {
            return None;
        };
        let same = |a: &str, b: &str| a.trim().to_lowercase() == b.trim().to_lowercase();
        let distinct = options.iter().enumerate().all(|(index, option)| {
            !options[..index]
                .iter()
                .any(|other| same(&other.label, &option.label) || other.value == option.value)
        });
        (field.required
            && (2..=3).contains(&options.len())
            && distinct
            && options.iter().all(|option| {
                let length = option.label.chars().count();
                length > 0
                    && length <= ACTION_LABEL_LIMIT
                    && !option.label.contains(char::is_control)
            }))
        .then_some(field)
    }
}

/// How the user answered a request from an MCP server.
#[derive(Clone, Debug, PartialEq)]
pub enum ElicitationReply {
    /// A browser step carries no content; a form carries its fields, possibly none.
    Accept(Option<BTreeMap<String, FieldValue>>),
    Decline,
    Cancel,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choice(value: &str, label: &str) -> Choice {
        Choice {
            value: value.into(),
            label: label.into(),
        }
    }

    fn field(key: &str, required: bool, kind: FieldKind) -> FormField {
        FormField {
            key: key.into(),
            title: key.into(),
            description: None,
            required,
            kind,
            default: vec![],
        }
    }

    fn raw(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn only_plain_https_links_open() {
        let link = |url| LinkRequest::new("Example".into(), "Reconnect".into(), url, None);
        assert_eq!(
            link("https://example.com:8443/auth?x=1").unwrap().host,
            "example.com:8443"
        );
        assert_eq!(link("https://example.com/").unwrap().host, "example.com");
        for url in [
            "http://example.com/",
            "javascript:alert(1)",
            "file:///etc/hosts",
            "/relative",
            "https://user:pw@example.com/",
            "https://user@example.com/",
            "https://",
            "not a url",
        ] {
            assert!(link(url).is_err(), "{url}");
        }
    }

    #[test]
    fn unset_false_zero_and_empty_text_stay_distinct() {
        let text = field(
            "t",
            false,
            FieldKind::Text {
                min_length: None,
                max_length: None,
                format: None,
            },
        );
        assert_eq!(text.value(&[]), Ok(None));
        assert_eq!(
            text.value(&raw(&[""])),
            Ok(Some(FieldValue::Text(String::new())))
        );
        let flag = field("b", false, FieldKind::Boolean);
        assert_eq!(
            flag.value(&raw(&["false"])),
            Ok(Some(FieldValue::Boolean(false)))
        );
        let count = field(
            "n",
            false,
            FieldKind::Integer {
                minimum: Some(0),
                maximum: Some(10),
            },
        );
        assert_eq!(count.value(&raw(&["0"])), Ok(Some(FieldValue::Integer(0))));
        assert!(count.value(&raw(&["1.5"])).is_err());
        assert!(count.value(&raw(&["11"])).is_err());
        let number = field(
            "x",
            true,
            FieldKind::Number {
                minimum: None,
                maximum: None,
            },
        );
        assert!(number.value(&raw(&["NaN"])).is_err());
        assert!(number.value(&raw(&["inf"])).is_err());
        assert_eq!(number.value(&[]), Err("Required".into()));
    }

    #[test]
    fn text_formats_and_lengths_are_checked() {
        let text = |format| {
            field(
                "t",
                true,
                FieldKind::Text {
                    min_length: Some(2),
                    max_length: Some(30),
                    format,
                },
            )
        };
        assert!(text(None).value(&raw(&["a"])).is_err());
        assert!(
            text(Some(TextFormat::Email))
                .value(&raw(&["a@example.com"]))
                .is_ok()
        );
        assert!(
            text(Some(TextFormat::Email))
                .value(&raw(&["nobody"]))
                .is_err()
        );
        assert!(
            text(Some(TextFormat::Date))
                .value(&raw(&["2030-02-30"]))
                .is_err()
        );
        assert!(
            text(Some(TextFormat::Date))
                .value(&raw(&["2030-02-28"]))
                .is_ok()
        );
        assert!(
            text(Some(TextFormat::DateTime))
                .value(&raw(&["2030-02-28T10:00:00Z"]))
                .is_ok()
        );
        assert!(
            text(Some(TextFormat::Uri))
                .value(&raw(&["mailto:a@example.com"]))
                .is_ok()
        );
    }

    #[test]
    fn choices_enforce_membership_and_limits() {
        let regions = field(
            "r",
            true,
            FieldKind::Choices {
                options: vec![choice("east", "East"), choice("west", "West")],
                min_items: Some(1),
                max_items: Some(1),
            },
        );
        assert_eq!(regions.value(&[]), Err("Required".into()));
        assert!(regions.value(&raw(&["north"])).is_err());
        assert!(regions.value(&raw(&["east", "west"])).is_err());
        assert!(regions.value(&raw(&["east", "east"])).is_err());
        assert_eq!(
            regions.value(&raw(&["east"])),
            Ok(Some(FieldValue::List(raw(&["east"]))))
        );
    }

    #[test]
    fn a_form_collects_only_what_was_set() {
        let form = FormRequest {
            server: "Example".into(),
            message: "Settings".into(),
            fields: vec![
                field(
                    "zone",
                    true,
                    FieldKind::Choice(vec![choice("z1", "Example")]),
                ),
                field(
                    "note",
                    false,
                    FieldKind::Text {
                        min_length: None,
                        max_length: Some(40),
                        format: None,
                    },
                ),
            ],
        };
        let mut held = BTreeMap::new();
        assert!(form.collect(&held).unwrap_err().contains_key("zone"));
        held.insert("zone".to_owned(), raw(&["z1"]));
        let values = form.collect(&held).unwrap();
        assert_eq!(values.len(), 1);
        assert_eq!(values["zone"], FieldValue::Text("z1".into()));
        let empty = FormRequest {
            server: "Example".into(),
            message: "Sure?".into(),
            fields: vec![],
        };
        assert_eq!(empty.collect(&BTreeMap::new()), Ok(BTreeMap::new()));
    }

    #[test]
    fn action_buttons_need_one_short_distinct_unpreselected_choice() {
        let form = |fields| FormRequest {
            server: "Example".into(),
            message: String::new(),
            fields,
        };
        let operation = |options: Vec<Choice>| field("operation", true, FieldKind::Choice(options));
        let two = vec![choice("purge", "Purge cache"), choice("keep", "Keep cache")];
        assert!(form(vec![operation(two.clone())]).action_field().is_some());
        assert!(
            form(vec![operation(vec![choice("a", "Only")])])
                .action_field()
                .is_none()
        );
        assert!(
            form(vec![operation(vec![
                choice("a", "Same"),
                choice("b", "Same")
            ])])
            .action_field()
            .is_none()
        );
        assert!(
            form(vec![operation(vec![
                choice("a", &"x".repeat(40)),
                choice("b", "Short")
            ])])
            .action_field()
            .is_none()
        );
        // A default never preselects an action: the card ignores it.
        let mut preselected = operation(two.clone());
        preselected.default = raw(&["purge"]);
        assert!(form(vec![preselected]).action_field().is_some());
        assert!(
            form(vec![operation(vec![
                choice("a", "Purge"),
                choice("b", " purge ")
            ])])
            .action_field()
            .is_none()
        );
        let mut optional = operation(two.clone());
        optional.required = false;
        assert!(form(vec![optional]).action_field().is_none());
        assert!(
            form(vec![operation(two), field("b", false, FieldKind::Boolean)])
                .action_field()
                .is_none()
        );
    }
}

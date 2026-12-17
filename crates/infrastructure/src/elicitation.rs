//! MCP elicitation requests as Codex and Claude Code relay them, in one place: the standard
//! form schema in, the standard reply out. Neither adapter has its own copy.
//!
//! Nothing here is logged. Messages, links, defaults and replies are the server's or the user's.

use serde_json::{Map, Value, json};
use smaller_talk_domain::{
    Choice, ElicitationReply, FieldKind, FieldValue, FormField, FormRequest, Interaction,
    InteractionKind, InteractionResponse, LinkRequest, TextFormat,
};

const MAX_FIELDS: usize = 20;
const MAX_OPTIONS: usize = 100;

/// What a provider sent, under either provider's field names. A field of the wrong type is a
/// malformed request, never an omitted one.
pub(crate) struct Elicitation<'a> {
    pub server: &'a Value,
    pub message: &'a Value,
    pub mode: &'a Value,
    pub url: &'a Value,
    pub elicitation_id: &'a Value,
    pub schema: &'a Value,
    pub property_order: &'a Value,
}

const MALFORMED: &str = "the request is malformed";

fn text(value: &Value) -> Result<Option<&str>, &'static str> {
    match value {
        Value::Null => Ok(None),
        Value::String(text) => Ok(Some(text)),
        _ => Err(MALFORMED),
    }
}

/// The card for a request, or why Smaller Talk cannot show one.
pub(crate) fn interaction(
    id: String,
    request: &Elicitation<'_>,
) -> Result<Interaction, &'static str> {
    let server = text(request.server)?.map(str::trim).unwrap_or_default();
    let server = if server.is_empty() {
        "An MCP server"
    } else {
        server
    }
    .to_owned();
    let message = text(request.message)?.unwrap_or_default().to_owned();
    let elicitation_id = text(request.elicitation_id)?.map(str::to_owned);
    let (kind, title) = match text(request.mode)? {
        Some("url") => {
            let link = LinkRequest::new(
                server.clone(),
                message,
                text(request.url)?.ok_or("the request has no link")?,
                elicitation_id,
            )?;
            (InteractionKind::OpenLink(link), "asks you to open a link")
        }
        Some("form") | None => {
            if prose_asks_for_secret(&message) {
                return Err("it asks for a password or other secret");
            }
            let fields = parse_form(request.schema, request.property_order)?;
            (
                InteractionKind::Form(FormRequest {
                    server: server.clone(),
                    message,
                    fields,
                }),
                "asks for your input",
            )
        }
        Some(_) => return Err("this kind of request is not supported"),
    };
    Ok(Interaction {
        id,
        title: format!("{server} {title}"),
        kind,
        deferred: false,
    })
}

/// The reply body both providers carry as the elicitation result.
pub(crate) fn reply(response: &InteractionResponse) -> Value {
    match &response.elicitation {
        Some(ElicitationReply::Accept(Some(content))) => json!({
            "action": "accept",
            "content": content
                .iter()
                .map(|(key, value)| (key.clone(), field_json(value)))
                .collect::<Map<_, _>>(),
        }),
        Some(ElicitationReply::Accept(None)) => json!({ "action": "accept" }),
        Some(ElicitationReply::Decline) => json!({ "action": "decline" }),
        // An answer that did not come from the card is never taken as consent.
        Some(ElicitationReply::Cancel) | None => json!({ "action": "cancel" }),
    }
}

pub(crate) fn is_elicitation(kind: &InteractionKind) -> bool {
    matches!(
        kind,
        InteractionKind::OpenLink(_) | InteractionKind::Form(_)
    )
}

pub(crate) fn cancel() -> Value {
    json!({ "action": "cancel" })
}

fn field_json(value: &FieldValue) -> Value {
    match value {
        FieldValue::Text(text) => json!(text),
        FieldValue::Integer(number) => json!(number),
        FieldValue::Number(number) => {
            serde_json::Number::from_f64(*number).map_or(Value::Null, Value::Number)
        }
        FieldValue::Boolean(flag) => json!(flag),
        FieldValue::List(values) => json!(values),
    }
}

fn parse_form(schema: &Value, order: &Value) -> Result<Vec<FormField>, &'static str> {
    const UNSUPPORTED: &str = "its form is not a standard flat form";
    if schema["type"] != "object" {
        return Err(UNSUPPORTED);
    }
    let properties = schema["properties"].as_object().ok_or(UNSUPPORTED)?;
    if properties.len() > MAX_FIELDS {
        return Err("its form has too many fields");
    }
    let required: Vec<&str> = match &schema["required"] {
        Value::Null => vec![],
        Value::Array(names) => names
            .iter()
            .map(|name| name.as_str().ok_or(UNSUPPORTED))
            .collect::<Result<_, _>>()?,
        _ => return Err(UNSUPPORTED),
    };
    if required.iter().any(|name| !properties.contains_key(*name)) {
        return Err(UNSUPPORTED);
    }
    let named: Vec<&str> = match order.as_array() {
        Some(order) => order.iter().filter_map(Value::as_str).collect(),
        None => vec![],
    };
    let valid = order
        .as_array()
        .is_some_and(|order| order.len() == named.len())
        && named.iter().all(|key| properties.contains_key(*key))
        && named
            .iter()
            .enumerate()
            .all(|(index, key)| !named[..index].contains(key));
    let mut keys: Vec<&String> = Vec::new();
    if valid {
        keys.extend(
            named
                .iter()
                .filter_map(|name| properties.get_key_value(*name).map(|(key, _)| key)),
        );
    }
    let first = keys.len();
    keys.extend(
        properties
            .keys()
            .filter(|key| !keys[..first].contains(key))
            .collect::<Vec<_>>(),
    );
    keys.into_iter()
        .map(|key| parse_field(key, &properties[key], required.contains(&key.as_str())))
        .collect()
}

fn parse_field(key: &str, schema: &Value, required: bool) -> Result<FormField, &'static str> {
    const UNSUPPORTED: &str = "its form has a field type Smaller Talk cannot show";
    const BAD_LIMIT: &str = "its form has a limit Smaller Talk cannot read";
    const BAD_DEFAULT: &str = "its form has a default that does not fit its field";
    if !schema.is_object() {
        return Err(UNSUPPORTED);
    }
    let title = text(&schema["title"])?;
    let description = text(&schema["description"])?;
    if secret_entry(key, title, description, schema) {
        return Err("its form asks for a password or other secret");
    }
    let ordered = |low: Option<f64>, high: Option<f64>| match (low, high) {
        (Some(low), Some(high)) if low > high => Err(BAD_LIMIT),
        _ => Ok(()),
    };
    let kind = match schema["type"].as_str() {
        Some("string") => match choices(schema)? {
            Some(options) => FieldKind::Choice(options),
            None => {
                let (min_length, max_length) =
                    (bound(&schema["minLength"])?, bound(&schema["maxLength"])?);
                ordered(min_length.map(|n| n as f64), max_length.map(|n| n as f64))?;
                FieldKind::Text {
                    min_length,
                    max_length,
                    format: match &schema["format"] {
                        Value::Null => None,
                        Value::String(format) => Some(match format.as_str() {
                            "email" => TextFormat::Email,
                            "uri" => TextFormat::Uri,
                            "date" => TextFormat::Date,
                            "date-time" => TextFormat::DateTime,
                            _ => return Err(UNSUPPORTED),
                        }),
                        _ => return Err(UNSUPPORTED),
                    },
                }
            }
        },
        Some("integer") => {
            let (minimum, maximum) = (
                integer_bound(&schema["minimum"])?,
                integer_bound(&schema["maximum"])?,
            );
            ordered(minimum.map(|n| n as f64), maximum.map(|n| n as f64))?;
            FieldKind::Integer { minimum, maximum }
        }
        Some("number") => {
            let (minimum, maximum) = (
                number_bound(&schema["minimum"])?,
                number_bound(&schema["maximum"])?,
            );
            ordered(minimum, maximum)?;
            FieldKind::Number { minimum, maximum }
        }
        Some("boolean") => FieldKind::Boolean,
        Some("array") => {
            let items = &schema["items"];
            // The standard titled form is `items: {anyOf: [{const, title}]}` with no
            // `type`; a plain enum must say it is a string, and no list may say otherwise.
            let titled = !items["anyOf"].is_null() || !items["oneOf"].is_null();
            let typed_ok = match &items["type"] {
                Value::Null => titled,
                kind => kind == "string",
            };
            if !items.is_object() || !typed_ok {
                return Err(UNSUPPORTED);
            }
            let (min_items, max_items) = (bound(&schema["minItems"])?, bound(&schema["maxItems"])?);
            ordered(min_items.map(|n| n as f64), max_items.map(|n| n as f64))?;
            FieldKind::Choices {
                options: choices(items)?.ok_or(UNSUPPORTED)?,
                min_items,
                max_items,
            }
        }
        _ => return Err(UNSUPPORTED),
    };
    let mut field = FormField {
        key: key.to_owned(),
        title: title
            .filter(|title| !title.trim().is_empty())
            .unwrap_or(key)
            .to_owned(),
        description: description.map(str::to_owned),
        required,
        kind,
        default: vec![],
    };
    // A default is taken as the schema wrote it. One of the wrong type, or that the field
    // would not accept, makes the form malformed; nothing is coerced or filtered.
    let default = default_raw(&schema["default"], &field.kind).ok_or(BAD_DEFAULT)?;
    if !default.is_empty() {
        if field.value(&default).is_err() {
            return Err(BAD_DEFAULT);
        }
        field.default = default;
    }
    Ok(field)
}

/// Words of a name or sentence, split at punctuation and at camelCase joins: `apiKey` is
/// `api key`.
fn words(text: &str) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    let mut words = vec![String::new()];
    for (index, &c) in chars.iter().enumerate() {
        if !c.is_alphanumeric() {
            words.push(String::new());
            continue;
        }
        let previous = index.checked_sub(1).map(|i| chars[i]);
        let next = chars.get(index + 1);
        let joins = c.is_uppercase()
            && previous.is_some_and(|p| {
                p.is_lowercase()
                    || p.is_ascii_digit()
                    || (p.is_uppercase() && next.is_some_and(|n| n.is_lowercase()))
            });
        if joins {
            words.push(String::new());
        }
        words.last_mut().unwrap().extend(c.to_lowercase());
    }
    words.retain(|word| !word.is_empty());
    words
}

const SECRET_PAIRS: [(&str, &str); 9] = [
    ("api", "key"),
    ("access", "key"),
    ("private", "key"),
    ("secret", "key"),
    ("client", "secret"),
    ("card", "number"),
    ("credit", "card"),
    ("debit", "card"),
    ("security", "code"),
];

fn has_pair(words: &[String]) -> bool {
    words.windows(2).any(|pair| {
        SECRET_PAIRS
            .iter()
            .any(|(a, b)| pair[0] == *a && pair[1] == *b)
    })
}

/// Words that name a credential or payment detail on their own.
fn names_secret(words: &[String], extra: &[&str]) -> bool {
    has_pair(words)
        || words.iter().any(|word| {
            [
                "password",
                "passwords",
                "passcode",
                "passphrase",
                "token",
                "cvv",
                "cvc",
            ]
            .contains(&word.as_str())
                || extra.contains(&word.as_str())
        })
}

/// Prose such as "Enter your API key": a secret named together with a request to supply it.
fn prose_asks_for_secret(text: &str) -> bool {
    const ENTRY: [&str; 10] = [
        "enter", "provide", "paste", "type", "share", "send", "input", "supply", "submit", "give",
    ];
    let words = words(text);
    names_secret(&words, &[]) && words.iter().any(|word| ENTRY.contains(&word.as_str()))
}

fn secret_entry(key: &str, title: Option<&str>, description: Option<&str>, schema: &Value) -> bool {
    if schema["format"] == "password" || schema["writeOnly"] == true {
        return true;
    }
    let name = words(&format!("{key} {}", title.unwrap_or_default()));
    names_secret(&name, &["secret", "secrets"])
        || prose_asks_for_secret(description.unwrap_or_default())
}

/// Options of a single or multiple choice, with their labels, or `None` for plain text.
fn choices(schema: &Value) -> Result<Option<Vec<Choice>>, &'static str> {
    const BAD: &str = "its form has choices Smaller Talk cannot show";
    let one_of = [&schema["oneOf"], &schema["anyOf"]];
    let listed: Vec<&Value> = one_of.into_iter().filter(|list| !list.is_null()).collect();
    let options = match (&schema["enum"], listed.as_slice()) {
        (Value::Null, []) => return Ok(None),
        (Value::Array(values), []) => {
            let names = match &schema["enumNames"] {
                Value::Null => None,
                Value::Array(names) if names.len() == values.len() => Some(names),
                _ => return Err(BAD),
            };
            values
                .iter()
                .enumerate()
                .map(|(index, value)| {
                    let value = value.as_str().ok_or(BAD)?;
                    let label = match names {
                        Some(names) => names[index].as_str().ok_or(BAD)?,
                        None => value,
                    };
                    Ok::<_, &'static str>(Choice {
                        value: value.to_owned(),
                        label: label.to_owned(),
                    })
                })
                .collect::<Result<Vec<_>, _>>()?
        }
        (Value::Null, [Value::Array(entries)]) => entries
            .iter()
            .map(|entry| {
                let value = entry["const"].as_str().ok_or(BAD)?;
                let label = text(&entry["title"]).map_err(|_| BAD)?.unwrap_or(value);
                Ok::<_, &'static str>(Choice {
                    value: value.to_owned(),
                    label: label.to_owned(),
                })
            })
            .collect::<Result<Vec<_>, _>>()?,
        _ => return Err(BAD),
    };
    let distinct = options
        .iter()
        .enumerate()
        .all(|(index, option)| !options[..index].iter().any(|o| o.value == option.value));
    if options.is_empty() || options.len() > MAX_OPTIONS || !distinct {
        return Err(BAD);
    }
    Ok(Some(options))
}

fn bound(value: &Value) -> Result<Option<usize>, &'static str> {
    match value {
        Value::Null => Ok(None),
        value => value
            .as_u64()
            .and_then(|bound| usize::try_from(bound).ok())
            .map(Some)
            .ok_or("its form has a limit Smaller Talk cannot read"),
    }
}

fn integer_bound(value: &Value) -> Result<Option<i64>, &'static str> {
    match value {
        Value::Null => Ok(None),
        value => value
            .as_i64()
            .map(Some)
            .ok_or("its form has a limit Smaller Talk cannot read"),
    }
}

fn number_bound(value: &Value) -> Result<Option<f64>, &'static str> {
    match value {
        Value::Null => Ok(None),
        value => value
            .as_f64()
            .filter(|bound| bound.is_finite())
            .map(Some)
            .ok_or("its form has a limit Smaller Talk cannot read"),
    }
}

/// A default in the card's raw form, or `None` if its JSON type does not fit the field.
/// An absent default, or an empty list, is an empty result.
fn default_raw(value: &Value, kind: &FieldKind) -> Option<Vec<String>> {
    Some(match (value, kind) {
        (Value::Null, _) => vec![],
        (Value::String(text), FieldKind::Text { .. } | FieldKind::Choice(_)) => vec![text.clone()],
        (Value::Number(number), FieldKind::Integer { .. }) => vec![number.as_i64()?.to_string()],
        (Value::Number(number), FieldKind::Number { .. }) => {
            number.as_f64().filter(|n| n.is_finite())?;
            vec![number.to_string()]
        }
        (Value::Bool(flag), FieldKind::Boolean) => vec![flag.to_string()],
        (Value::Array(values), FieldKind::Choices { .. }) => values
            .iter()
            .map(|value| value.as_str().map(str::to_owned))
            .collect::<Option<_>>()?,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn schema() -> Value {
        json!({
            "type": "object",
            "required": ["zone", "count", "preview", "regions"],
            "properties": {
                "zone": {"type":"string","oneOf":[{"const":"z1","title":"Example"},{"const":"z2","title":"Test"}]},
                "count": {"type":"integer","minimum":0,"maximum":10},
                "preview": {"type":"boolean"},
                "regions": {"type":"array","items":{"type":"string","enum":["east","west"]},"minItems":1},
                "note": {"type":"string","maxLength":40}
            }
        })
    }

    fn form(schema: &Value, order: &Value) -> Result<Vec<FormField>, &'static str> {
        parse_form(schema, order)
    }

    #[test]
    fn the_standard_fixture_parses_and_answers_in_order() {
        let fields = form(
            &schema(),
            &json!(["zone", "count", "preview", "regions", "note"]),
        )
        .unwrap();
        let keys: Vec<_> = fields.iter().map(|f| f.key.as_str()).collect();
        assert_eq!(keys, ["zone", "count", "preview", "regions", "note"]);
        assert!(fields[0].required && !fields[4].required);
        let FieldKind::Choice(zone) = &fields[0].kind else {
            panic!("zone is a choice");
        };
        assert_eq!(
            (zone[0].value.as_str(), zone[0].label.as_str()),
            ("z1", "Example")
        );
    }

    #[test]
    fn provider_order_is_honored_only_when_valid() {
        let keys = |order: Value| -> Vec<String> {
            form(&schema(), &order)
                .unwrap()
                .into_iter()
                .map(|f| f.key)
                .collect()
        };
        assert_eq!(keys(json!(["note", "zone"]))[..2], ["note", "zone"]);
        let stable = keys(Value::Null);
        assert_eq!(keys(json!(["missing"])), stable);
        assert_eq!(keys(json!(["zone", "zone"])), stable);
    }

    #[test]
    fn unsupported_forms_are_refused_whole() {
        for bad in [
            json!({"type":"array"}),
            json!({"type":"object"}),
            json!({"type":"object","properties":{"a":{"type":"object"}}}),
            json!({"type":"object","properties":{"a":{"type":"string","format":"hostname"}}}),
            json!({"type":"object","properties":{"password":{"type":"string"}}}),
            json!({"type":"object","properties":{"a":{"type":"string","title":"API key"}}}),
            json!({"type":"object","properties":{"a":{"type":"string","format":"password"}}}),
            json!({"type":"object","properties":{"a":{"type":"integer","minimum":1.5}}}),
        ] {
            assert!(form(&bad, &Value::Null).is_err(), "{bad}");
        }
    }

    #[test]
    fn defaults_keep_their_json_type_and_never_repair() {
        let fields = form(
            &json!({"type":"object","properties":{
                "a":{"type":"integer","maximum":5,"default":3},
                "b":{"type":"boolean","default":false},
                "c":{"type":"string","default":""},
                "d":{"type":"array","items":{"type":"string","enum":["x","y"]},"default":["x"]}
            }}),
            &Value::Null,
        )
        .unwrap();
        assert_eq!(fields[0].default, ["3"]);
        assert_eq!(fields[1].default, ["false"]);
        assert_eq!(fields[2].default, [""], "an empty default is a value");
        assert_eq!(fields[3].default, ["x"]);
        for bad in [
            json!({"type":"integer","default":"3"}),
            json!({"type":"integer","default":3.0}),
            json!({"type":"integer","maximum":5,"default":9}),
            json!({"type":"boolean","default":"false"}),
            json!({"type":"string","default":5}),
            json!({"type":"number","default":"1.5"}),
            json!({"type":"array","items":{"type":"string","enum":["x"]},"default":["x",1]}),
            json!({"type":"array","items":{"type":"string","enum":["x"]},"default":["x","z"]}),
        ] {
            let schema = json!({"type":"object","properties":{"a":bad.clone()}});
            assert!(form(&schema, &Value::Null).is_err(), "{bad}");
        }
    }

    #[test]
    fn malformed_schemas_are_rejected_not_trimmed() {
        for bad in [
            json!({"type":"object","required":["ghost"],"properties":{"a":{"type":"string"}}}),
            json!({"type":"object","required":"a","properties":{"a":{"type":"string"}}}),
            json!({"type":"object","properties":{"a":"string"}}),
            json!({"type":"object","properties":{"a":{"type":"string","enum":["x","y"],"enumNames":["X"]}}}),
            json!({"type":"object","properties":{"a":{"type":"string","enum":["x"],"enumNames":"X"}}}),
            json!({"type":"object","properties":{"a":{"type":"string","enum":"x"}}}),
            json!({"type":"object","properties":{"a":{"type":"string","enum":["x",1]}}}),
            json!({"type":"object","properties":{"a":{"type":"string","enum":["x","x"]}}}),
            json!({"type":"object","properties":{"a":{"type":"string","oneOf":[{"const":"x","title":5}]}}}),
            json!({"type":"object","properties":{"a":{"type":"string","oneOf":[{"title":"X"}]}}}),
            json!({"type":"object","properties":{"a":{"type":"string","oneOf":"x"}}}),
            json!({"type":"object","properties":{"a":{"type":"string","enum":["x"],"oneOf":[{"const":"x"}]}}}),
            json!({"type":"object","properties":{"a":{"type":"array","items":{"type":"string"}}}}),
            json!({"type":"object","properties":{"a":{"type":"array","items":{"enum":["x"]}}}}),
            json!({"type":"object","properties":{"a":{"type":"string","format":5}}}),
            json!({"type":"object","properties":{"a":{"type":"string","title":5}}}),
            json!({"type":"object","properties":{"a":{"type":"string","description":[]}}}),
            json!({"type":"object","properties":{"a":{"type":"string","minLength":5,"maxLength":2}}}),
            json!({"type":"object","properties":{"a":{"type":"integer","minimum":5,"maximum":2}}}),
            json!({"type":"object","properties":{"a":{"type":"string","maxLength":"9"}}}),
        ] {
            assert!(form(&bad, &Value::Null).is_err(), "{bad}");
        }
    }

    #[test]
    fn titled_multi_select_needs_no_items_type_but_never_conflicts() {
        let array = |items: Value| json!({"type":"object","properties":{"a":{"type":"array","items":items}}});
        let standard =
            json!({"anyOf":[{"const":"east","title":"East"},{"const":"west","title":"West"}]});
        let fields = form(&array(standard), &Value::Null).unwrap();
        let FieldKind::Choices { options, .. } = &fields[0].kind else {
            panic!("a titled multi-select is choices");
        };
        let pairs: Vec<_> = options
            .iter()
            .map(|o| (o.value.as_str(), o.label.as_str()))
            .collect();
        assert_eq!(pairs, [("east", "East"), ("west", "West")]);

        let typed = json!({"type":"string","oneOf":[{"const":"x","title":"X"}]});
        assert!(form(&array(typed), &Value::Null).is_ok());
        for bad in [
            json!({"type":"number","anyOf":[{"const":"x","title":"X"}]}),
            json!({"type":"integer","enum":["x"]}),
            json!({"enum":["x"]}),
            json!({"anyOf":[{"const":1,"title":"One"}]}),
        ] {
            assert!(form(&array(bad.clone()), &Value::Null).is_err(), "{bad}");
        }
    }

    #[test]
    fn secret_requests_are_refused_wherever_they_are_written() {
        let field = |extra: Value| {
            let mut field = json!({"type":"string"});
            field
                .as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            json!({"type":"object","properties":{"value":field}})
        };
        for bad in [
            field(json!({"description":"Enter your API key"})),
            field(json!({"description":"Please paste the access token here"})),
            field(json!({"title":"API key"})),
            field(json!({"title":"Card number"})),
        ] {
            assert!(form(&bad, &Value::Null).is_err(), "{bad}");
        }
        for key in [
            "apiKey",
            "APIKey",
            "api_key",
            "accessToken",
            "client_secret",
            "cardNumber",
            "CVV",
            "userPassword",
        ] {
            let bad = json!({"type":"object","properties":{key:{"type":"string"}}});
            assert!(form(&bad, &Value::Null).is_err(), "{key}");
        }
        for fine in [
            json!({"type":"object","properties":{"max_tokens":{"type":"integer","description":"Maximum tokens to generate"}}}),
            json!({"type":"object","properties":{"keyboard":{"type":"string","description":"Enter the keyboard layout"}}}),
            json!({"type":"object","properties":{"note":{"type":"string","description":"Tell us what you think"}}}),
        ] {
            assert!(form(&fine, &Value::Null).is_ok(), "{fine}");
        }
        let fixture = schema();
        let mut request = request(None, None, &fixture);
        let message = json!("Please provide your password to continue");
        request.message = &message;
        assert!(interaction("1".into(), &request).is_err());
        let fine = json!("Choose how to continue");
        request.message = &fine;
        assert!(interaction("1".into(), &request).is_ok());
    }

    #[test]
    fn legacy_enum_names_label_the_original_values() {
        let fields = form(
            &json!({"type":"object","properties":{"a":{"type":"string","enum":["x","y"],"enumNames":["Ex","Why"]}}}),
            &Value::Null,
        )
        .unwrap();
        let FieldKind::Choice(options) = &fields[0].kind else {
            panic!("a choice");
        };
        assert_eq!(
            (options[1].value.as_str(), options[1].label.as_str()),
            ("y", "Why")
        );
    }

    fn request<'a>(
        mode: Option<&'a str>,
        url: Option<&'a str>,
        schema: &'a Value,
    ) -> Elicitation<'a> {
        // The values live as long as the test; leaking keeps the fixture simple.
        let leak = |value: Value| -> &'static Value { Box::leak(Box::new(value)) };
        Elicitation {
            server: leak(json!("Example")),
            message: leak(json!("Reconnect")),
            mode: mode.map_or(leak(Value::Null), |mode| leak(json!(mode))),
            url: url.map_or(leak(Value::Null), |url| leak(json!(url))),
            elicitation_id: leak(json!("e1")),
            schema,
            property_order: leak(Value::Null),
        }
    }

    #[test]
    fn malformed_request_fields_are_not_taken_as_omitted() {
        let schema = schema();
        for tweak in [
            |r: &mut Elicitation<'static>| r.mode = Box::leak(Box::new(json!(5))),
            |r: &mut Elicitation<'static>| r.mode = Box::leak(Box::new(json!(["form"]))),
            |r: &mut Elicitation<'static>| r.message = Box::leak(Box::new(json!({"a":1}))),
            |r: &mut Elicitation<'static>| r.server = Box::leak(Box::new(json!(7))),
            |r: &mut Elicitation<'static>| r.elicitation_id = Box::leak(Box::new(json!(7))),
        ] {
            let schema: &'static Value = Box::leak(Box::new(schema.clone()));
            let mut bad = request(None, None, schema);
            tweak(&mut bad);
            assert!(interaction("1".into(), &bad).is_err());
        }
        let mut bad_url = request(Some("url"), None, &Value::Null);
        bad_url.url = Box::leak(Box::new(json!(5)));
        assert!(interaction("1".into(), &bad_url).is_err());
        // With no mode a link request is not a form, whatever else it carries.
        let mut stray = request(None, Some("https://example.com/"), &Value::Null);
        stray.mode = &Value::Null;
        assert!(interaction("1".into(), &stray).is_err());
    }

    #[test]
    fn modes_are_never_guessed() {
        let none = Value::Null;
        assert!(
            interaction(
                "1".into(),
                &request(Some("url"), Some("https://example.com/"), &none)
            )
            .is_ok()
        );
        assert!(
            interaction(
                "1".into(),
                &request(Some("url"), Some("http://example.com/"), &none)
            )
            .is_err()
        );
        assert!(interaction("1".into(), &request(Some("url"), None, &none)).is_err());
        assert!(interaction("1".into(), &request(None, None, &none)).is_err());
        assert!(interaction("1".into(), &request(Some("openai/form"), None, &schema())).is_err());
        assert!(interaction("1".into(), &request(Some("approve"), None, &schema())).is_err());
        let form = interaction("1".into(), &request(None, None, &schema())).unwrap();
        assert!(matches!(form.kind, InteractionKind::Form(_)));
    }

    #[test]
    fn replies_carry_only_what_the_user_chose() {
        let answer = |reply| InteractionResponse {
            elicitation: reply,
            ..Default::default()
        };
        assert_eq!(
            reply(&answer(Some(ElicitationReply::Accept(None)))),
            json!({"action":"accept"})
        );
        assert_eq!(
            reply(&answer(Some(ElicitationReply::Decline))),
            json!({"action":"decline"})
        );
        assert_eq!(
            reply(&answer(Some(ElicitationReply::Cancel))),
            json!({"action":"cancel"})
        );
        // `approved` alone is never consent.
        assert_eq!(
            reply(&InteractionResponse {
                approved: true,
                ..Default::default()
            }),
            json!({"action":"cancel"})
        );
        let content = BTreeMap::from([
            ("count".to_owned(), FieldValue::Integer(0)),
            ("preview".to_owned(), FieldValue::Boolean(false)),
            ("zone".to_owned(), FieldValue::Text("z1".into())),
            ("regions".to_owned(), FieldValue::List(vec!["east".into()])),
        ]);
        assert_eq!(
            reply(&answer(Some(ElicitationReply::Accept(Some(content))))),
            json!({"action":"accept","content":{"zone":"z1","count":0,"preview":false,"regions":["east"]}})
        );
        assert_eq!(
            reply(&answer(Some(ElicitationReply::Accept(Some(
                BTreeMap::new()
            ))))),
            json!({"action":"accept","content":{}})
        );
    }
}

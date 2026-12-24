//! What an ACP Provider asks the user through `elicitation/create`, normalized into Shaman's
//! provider-neutral [`Questionnaire`] model (ADR 0019, ADR 0092).
//!
//! Interactive Sessions advertise form-mode elicitation alone
//! (`clientCapabilities.elicitation.form: {}`). URL-mode and unknown-mode requests are refused
//! `-32602` (`Invalid params`) by the transport; here, form requests outside this Session or
//! containing an unknown property type are answered `cancel` rather than misrendered, and every
//! supported property (`string`, single-select `enum`/`oneOf`, multi-select `array`, `boolean`,
//! `integer`, `number`) maps to a [`Question`] whose Answer is validated before the live request
//! is consumed.

use std::{
    collections::{HashMap, HashSet},
    fmt::Display,
    sync::Mutex as StdMutex,
};

use serde::Deserialize;
use serde_json::{Map, Number, Value};

use super::wire::{
    CreateElicitationParams, CreateElicitationResponse, ElicitationEnumOption, INVALID_PARAMS,
    lenient,
};
use crate::{
    protocol::{
        Answer, Question, QuestionAnswer, QuestionChoice, Questionnaire, QuestionnaireId,
        QuestionnaireSubmission,
    },
    provider::ProviderError,
};

/// One Session's live `elicitation/create` requests, held only while waiting on an Answer or
/// withdrawal.
pub(super) struct ElicitationRequests {
    acp_session_id: String,
    held: StdMutex<HashMap<QuestionnaireId, Held>>,
}

struct Held {
    request_id: Value,
    questionnaire: Questionnaire,
    bindings: Vec<QuestionBinding>,
}

/// What a Session makes of an incoming form-mode `elicitation/create` request.
pub(super) enum ElicitationHandling {
    /// Refused at the JSON-RPC layer (e.g. malformed form schema).
    Reject { code: i64, message: &'static str },
    /// Answered at once without raising a Questionnaire (e.g. unknown property type or
    /// non-session scope).
    Answer(CreateElicitationResponse),
    /// Held live and raised to the user as this Questionnaire.
    Raise(Questionnaire),
}

struct QuestionBinding {
    key: String,
    /// Optional `<key>_other` plain-string sibling folded into a choice Question's freeform input.
    other_key: Option<String>,
    kind: AnswerKind,
}

enum AnswerKind {
    SingleSelect,
    MultiSelect {
        min_items: Option<usize>,
        max_items: Option<usize>,
    },
    PlainString {
        min_length: Option<usize>,
        max_length: Option<usize>,
    },
    Boolean,
    Integer {
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
    Number {
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
}

struct PropertySpec {
    title: Option<String>,
    description: Option<String>,
    kind: PropertyKind,
}

enum PropertyKind {
    SingleSelect(Vec<ElicitationEnumOption>),
    MultiSelect {
        min_items: Option<usize>,
        max_items: Option<usize>,
        options: Vec<ElicitationEnumOption>,
    },
    PlainString {
        min_length: Option<usize>,
        max_length: Option<usize>,
        unconstrained: bool,
    },
    Boolean,
    Integer {
        minimum: Option<i64>,
        maximum: Option<i64>,
    },
    Number {
        minimum: Option<f64>,
        maximum: Option<f64>,
    },
}

enum DecodedProperty {
    Valid(PropertySpec),
    Invalid,
    Unsupported,
}

impl ElicitationRequests {
    pub(super) fn new(acp_session_id: String) -> Self {
        Self {
            acp_session_id,
            held: StdMutex::new(HashMap::new()),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, HashMap<QuestionnaireId, Held>> {
        self.held
            .lock()
            .expect("ACP elicitation lock is not poisoned")
    }

    /// Maps an incoming form-mode `elicitation/create` into a live [`Questionnaire`], an
    /// immediate `cancel`, or a JSON-RPC `-32602` refusal.
    pub(super) fn handle(
        &self,
        request_id: Value,
        params: CreateElicitationParams,
    ) -> ElicitationHandling {
        // Only session-scoped elicitations belonging to this Session can surface in its
        // Transcript; request-scoped or foreign-session elicitations are answered `cancel`.
        if params.request_id.is_some()
            || params.session_id.as_deref() != Some(self.acp_session_id.as_str())
        {
            return ElicitationHandling::Answer(CreateElicitationResponse::Cancel);
        }
        let Some(schema) = params.requested_schema else {
            return ElicitationHandling::Reject {
                code: INVALID_PARAMS,
                message: "Form elicitation requires requestedSchema",
            };
        };
        let valid_object_type = match schema.kind.as_ref() {
            None | Some(Value::Null) => true,
            Some(Value::String(kind)) => kind == "object",
            Some(_) => false,
        };
        if !valid_object_type {
            return ElicitationHandling::Reject {
                code: INVALID_PARAMS,
                message: "Elicitation requestedSchema must have type \"object\"",
            };
        }
        if schema.properties.is_empty() {
            return ElicitationHandling::Reject {
                code: INVALID_PARAMS,
                message: "Elicitation requestedSchema has no properties",
            };
        }

        let mut specs = Vec::with_capacity(schema.properties.len());
        let mut saw_unsupported = false;
        for (key, value) in &schema.properties {
            match decode_property(value) {
                DecodedProperty::Valid(spec) => specs.push((key.clone(), spec)),
                DecodedProperty::Invalid => {
                    return ElicitationHandling::Reject {
                        code: INVALID_PARAMS,
                        message: "Elicitation requestedSchema contains an invalid property",
                    };
                }
                DecodedProperty::Unsupported => saw_unsupported = true,
            }
        }
        if saw_unsupported {
            return ElicitationHandling::Answer(CreateElicitationResponse::Cancel);
        }

        let companions = find_companion_other_indices(&specs, &schema.required);
        let consumed: HashSet<usize> = companions.values().copied().collect();
        let only_question = specs.len() - consumed.len() == 1;

        let context_title = non_empty(schema.title.as_deref())
            .or_else(|| non_empty(Some(params.message.as_str())))
            .or_else(|| non_empty(schema.description.as_deref()));
        let message = non_empty(Some(params.message.as_str()))
            .or_else(|| non_empty(schema.description.as_deref()));

        let mut questions = Vec::new();
        let mut bindings = Vec::new();
        for (index, (key, spec)) in specs.iter().enumerate() {
            if consumed.contains(&index) {
                continue;
            }
            let required = schema.required.iter().any(|name| name == key);
            let other_key = companions
                .get(&index)
                .map(|&other_index| specs[other_index].0.clone());
            let (question, binding) = build_question(
                key,
                spec,
                required,
                other_key,
                context_title,
                message,
                only_question,
            );
            questions.push(question);
            bindings.push(binding);
        }

        let questionnaire = Questionnaire {
            id: QuestionnaireId::new(),
            questions,
        };
        let mut held = self.held();
        if held.values().any(|entry| entry.request_id == request_id) {
            return ElicitationHandling::Reject {
                code: INVALID_PARAMS,
                message: "Duplicate live elicitation request ID",
            };
        }
        held.insert(
            questionnaire.id,
            Held {
                request_id,
                questionnaire: questionnaire.clone(),
                bindings,
            },
        );
        ElicitationHandling::Raise(questionnaire)
    }

    /// Validates `submission` against the held Questionnaire and, only once valid, removes the
    /// held entry and returns the ACP request ID and wire response to send. Validation failures
    /// return [`ProviderError::questionnaire_rejected`] and leave the request live for retry.
    pub(super) fn take_answer(
        &self,
        id: QuestionnaireId,
        submission: QuestionnaireSubmission,
        provider_name: &str,
    ) -> Result<(Value, CreateElicitationResponse), ProviderError> {
        let mut held = self.held();
        let entry = held.get(&id).ok_or_else(|| {
            ProviderError::new(format!(
                "{provider_name} no longer waits on this questionnaire"
            ))
        })?;
        let response = match submission {
            QuestionnaireSubmission::Decline => CreateElicitationResponse::Decline,
            QuestionnaireSubmission::Answer { answer } => {
                entry
                    .questionnaire
                    .validate(&answer)
                    .map_err(ProviderError::questionnaire_rejected)?;
                let content = encode_answer(&entry.bindings, &answer)?;
                CreateElicitationResponse::Accept { content }
            }
        };
        let removed = held.remove(&id).expect("validated live elicitation");
        Ok((removed.request_id, response))
    }

    /// Removes the held Questionnaire matching an agent's `$/cancel_request` notification,
    /// returning its ID so the Session can withdraw it.
    pub(super) fn cancel_by_request_id(&self, request_id: &Value) -> Option<QuestionnaireId> {
        let mut held = self.held();
        let id = held
            .iter()
            .find_map(|(id, entry)| (&entry.request_id == request_id).then_some(*id))?;
        held.remove(&id);
        Some(id)
    }

    /// Drops every held Questionnaire when their Turn settles or is cancelled.
    pub(super) fn forget_all(&self) {
        self.held().clear();
    }
}

fn non_empty(text: Option<&str>) -> Option<&str> {
    text.map(str::trim).filter(|text| !text.is_empty())
}

fn is_recommended(label: &str) -> bool {
    let lower = label.trim().to_ascii_lowercase();
    lower.starts_with("(recommended)") || lower.ends_with("(recommended)")
}

/// Maps each optional choice property index to the index of its optional unconstrained
/// `<key>_other` string sibling, regardless of key ordering.
fn find_companion_other_indices(
    specs: &[(String, PropertySpec)],
    required: &[String],
) -> HashMap<usize, usize> {
    let index_by_key: HashMap<&str, usize> = specs
        .iter()
        .enumerate()
        .map(|(index, (key, _))| (key.as_str(), index))
        .collect();
    let mut pairs = HashMap::new();
    for (index, (key, spec)) in specs.iter().enumerate() {
        if !matches!(
            spec.kind,
            PropertyKind::SingleSelect(_) | PropertyKind::MultiSelect { .. }
        ) || required.iter().any(|name| name == key)
        {
            continue;
        }
        let other_name = format!("{key}_other");
        let Some(&other_index) = index_by_key.get(other_name.as_str()) else {
            continue;
        };
        if required.iter().any(|name| name == &other_name) {
            continue;
        }
        if matches!(
            specs[other_index].1.kind,
            PropertyKind::PlainString {
                unconstrained: true,
                ..
            }
        ) {
            pairs.insert(index, other_index);
        }
    }
    pairs
}

fn build_question(
    key: &str,
    spec: &PropertySpec,
    required: bool,
    other_key: Option<String>,
    context_title: Option<&str>,
    message: Option<&str>,
    only_question: bool,
) -> (Question, QuestionBinding) {
    let (title, text) = derive_labels(
        key,
        non_empty(spec.title.as_deref()),
        non_empty(spec.description.as_deref()),
        context_title,
        message,
        only_question,
    );

    let (choices, multiple, freeform, combine_freeform, kind) = match &spec.kind {
        PropertyKind::SingleSelect(options) => {
            let has_other = other_key.is_some();
            (
                to_choices(options),
                false,
                has_other,
                has_other,
                AnswerKind::SingleSelect,
            )
        }
        PropertyKind::MultiSelect {
            min_items,
            max_items,
            options,
        } => {
            let has_other = other_key.is_some();
            (
                to_choices(options),
                true,
                has_other,
                has_other,
                AnswerKind::MultiSelect {
                    min_items: *min_items,
                    max_items: *max_items,
                },
            )
        }
        PropertyKind::PlainString {
            min_length,
            max_length,
            ..
        } => (
            Vec::new(),
            false,
            true,
            false,
            AnswerKind::PlainString {
                min_length: *min_length,
                max_length: *max_length,
            },
        ),
        PropertyKind::Boolean => (
            vec![
                QuestionChoice {
                    id: "true".to_owned(),
                    label: "Yes".to_owned(),
                    description: None,
                    recommended: false,
                },
                QuestionChoice {
                    id: "false".to_owned(),
                    label: "No".to_owned(),
                    description: None,
                    recommended: false,
                },
            ],
            false,
            false,
            false,
            AnswerKind::Boolean,
        ),
        PropertyKind::Integer { minimum, maximum } => (
            Vec::new(),
            false,
            true,
            false,
            AnswerKind::Integer {
                minimum: *minimum,
                maximum: *maximum,
            },
        ),
        PropertyKind::Number { minimum, maximum } => (
            Vec::new(),
            false,
            true,
            false,
            AnswerKind::Number {
                minimum: *minimum,
                maximum: *maximum,
            },
        ),
    };

    (
        Question {
            id: key.to_owned(),
            title,
            text,
            choices,
            multiple,
            freeform,
            combine_freeform,
            secret: false,
            required,
        },
        QuestionBinding {
            key: key.to_owned(),
            other_key,
            kind,
        },
    )
}

fn eyebrow(context_title: Option<&str>, shown: &str) -> Option<String> {
    context_title
        .filter(|heading| *heading != shown)
        .map(str::to_owned)
}

fn derive_labels(
    key: &str,
    prop_title: Option<&str>,
    prop_description: Option<&str>,
    context_title: Option<&str>,
    message: Option<&str>,
    only_question: bool,
) -> (Option<String>, String) {
    match (prop_title, prop_description) {
        (Some(title), Some(description)) => (Some(title.to_owned()), description.to_owned()),
        (Some(title), None) => (eyebrow(context_title, title), title.to_owned()),
        (None, Some(description)) => (eyebrow(context_title, description), description.to_owned()),
        (None, None) => {
            let text = if only_question {
                message.unwrap_or(key)
            } else {
                key
            };
            (eyebrow(context_title, text), text.to_owned())
        }
    }
}

fn to_choices(options: &[ElicitationEnumOption]) -> Vec<QuestionChoice> {
    options
        .iter()
        .map(|option| QuestionChoice {
            id: option.value.clone(),
            recommended: is_recommended(&option.title),
            label: option.title.clone(),
            description: option.description.clone(),
        })
        .collect()
}

fn has_unique_values(options: &[ElicitationEnumOption]) -> bool {
    !options.is_empty()
        && options.iter().enumerate().all(|(index, option)| {
            !options[..index]
                .iter()
                .any(|earlier| earlier.value == option.value)
        })
}

fn untitled_options(values: Vec<String>) -> Vec<ElicitationEnumOption> {
    values
        .into_iter()
        .map(|value| ElicitationEnumOption {
            title: value.clone(),
            value,
            description: None,
        })
        .collect()
}

#[derive(Deserialize)]
struct PropertyMeta {
    #[serde(default, deserialize_with = "lenient")]
    title: Option<String>,
    #[serde(default, deserialize_with = "lenient")]
    description: Option<String>,
}

fn decode_property(value: &Value) -> DecodedProperty {
    let Some(object) = value.as_object() else {
        return DecodedProperty::Invalid;
    };
    let Some(kind) = object.get("type").and_then(Value::as_str) else {
        return DecodedProperty::Invalid;
    };
    let Ok(meta) = serde_json::from_value::<PropertyMeta>(value.clone()) else {
        return DecodedProperty::Invalid;
    };
    let decoded_kind = match kind {
        "string" => decode_string_kind(value),
        "array" => decode_array_kind(value),
        "boolean" => Ok(PropertyKind::Boolean),
        "integer" => decode_integer_kind(value),
        "number" => decode_number_kind(value),
        _ => return DecodedProperty::Unsupported,
    };
    match decoded_kind {
        Ok(kind) => DecodedProperty::Valid(PropertySpec {
            title: meta.title,
            description: meta.description,
            kind,
        }),
        Err(KindDecodeError::Invalid) => DecodedProperty::Invalid,
        Err(KindDecodeError::Unsupported) => DecodedProperty::Unsupported,
    }
}

enum KindDecodeError {
    Invalid,
    Unsupported,
}

fn decode_string_kind(value: &Value) -> Result<PropertyKind, KindDecodeError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Raw {
        #[serde(default, deserialize_with = "lenient")]
        min_length: Option<usize>,
        #[serde(default, deserialize_with = "lenient")]
        max_length: Option<usize>,
        #[serde(default, deserialize_with = "lenient")]
        format: Option<String>,
        #[serde(default, deserialize_with = "lenient")]
        pattern: Option<String>,
        #[serde(rename = "enum", default)]
        enum_values: Option<Vec<String>>,
        #[serde(default)]
        one_of: Option<Vec<ElicitationEnumOption>>,
    }

    let raw = serde_json::from_value::<Raw>(value.clone()).map_err(|_| KindDecodeError::Invalid)?;
    if let Some(options) = raw.one_of {
        return has_unique_values(&options)
            .then_some(PropertyKind::SingleSelect(options))
            .ok_or(KindDecodeError::Invalid);
    }
    if let Some(values) = raw.enum_values {
        let options = untitled_options(values);
        return has_unique_values(&options)
            .then_some(PropertyKind::SingleSelect(options))
            .ok_or(KindDecodeError::Invalid);
    }
    let unconstrained = raw.min_length.is_none()
        && raw.max_length.is_none()
        && raw.format.is_none()
        && raw.pattern.is_none();
    Ok(PropertyKind::PlainString {
        min_length: raw.min_length,
        max_length: raw.max_length,
        unconstrained,
    })
}

fn decode_array_kind(value: &Value) -> Result<PropertyKind, KindDecodeError> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Raw {
        #[serde(default, deserialize_with = "lenient")]
        min_items: Option<usize>,
        #[serde(default, deserialize_with = "lenient")]
        max_items: Option<usize>,
        items: Option<Value>,
    }

    let raw = serde_json::from_value::<Raw>(value.clone()).map_err(|_| KindDecodeError::Invalid)?;
    let items = raw
        .items
        .as_ref()
        .and_then(Value::as_object)
        .ok_or(KindDecodeError::Invalid)?;
    let options = if let Some(any_of) = items.get("anyOf") {
        serde_json::from_value::<Vec<ElicitationEnumOption>>(any_of.clone())
            .map_err(|_| KindDecodeError::Invalid)?
    } else {
        match items.get("type").and_then(Value::as_str) {
            Some("string") => {
                let enum_value = items.get("enum").ok_or(KindDecodeError::Invalid)?;
                let values = serde_json::from_value::<Vec<String>>(enum_value.clone())
                    .map_err(|_| KindDecodeError::Invalid)?;
                untitled_options(values)
            }
            Some(_) => return Err(KindDecodeError::Unsupported),
            None => return Err(KindDecodeError::Invalid),
        }
    };
    has_unique_values(&options)
        .then_some(PropertyKind::MultiSelect {
            min_items: raw.min_items,
            max_items: raw.max_items,
            options,
        })
        .ok_or(KindDecodeError::Invalid)
}

fn decode_integer_kind(value: &Value) -> Result<PropertyKind, KindDecodeError> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default, deserialize_with = "lenient")]
        minimum: Option<i64>,
        #[serde(default, deserialize_with = "lenient")]
        maximum: Option<i64>,
    }
    let raw = serde_json::from_value::<Raw>(value.clone()).map_err(|_| KindDecodeError::Invalid)?;
    Ok(PropertyKind::Integer {
        minimum: raw.minimum,
        maximum: raw.maximum,
    })
}

fn decode_number_kind(value: &Value) -> Result<PropertyKind, KindDecodeError> {
    #[derive(Deserialize)]
    struct Raw {
        #[serde(default, deserialize_with = "lenient")]
        minimum: Option<f64>,
        #[serde(default, deserialize_with = "lenient")]
        maximum: Option<f64>,
    }
    let raw = serde_json::from_value::<Raw>(value.clone()).map_err(|_| KindDecodeError::Invalid)?;
    Ok(PropertyKind::Number {
        minimum: raw.minimum,
        maximum: raw.maximum,
    })
}

fn encode_answer(
    bindings: &[QuestionBinding],
    answer: &Answer,
) -> Result<Map<String, Value>, ProviderError> {
    let mut content = Map::new();
    for (index, (binding, given)) in bindings.iter().zip(&answer.questions).enumerate() {
        let label = format!("Question {} ({:?})", index + 1, binding.key);
        match (&binding.kind, given) {
            (_, QuestionAnswer::Omitted) => {}
            (AnswerKind::SingleSelect, QuestionAnswer::Selected { choices }) => {
                if let Some(choice) = choices.first() {
                    content.insert(binding.key.clone(), Value::String(choice.clone()));
                }
            }
            (AnswerKind::SingleSelect, QuestionAnswer::Freeform { text }) => {
                let Some(other_key) = &binding.other_key else {
                    return Err(ProviderError::questionnaire_rejected(format!(
                        "{label} accepts only one of its choices."
                    )));
                };
                content.insert(other_key.clone(), Value::String(text.clone()));
            }
            (AnswerKind::SingleSelect, QuestionAnswer::SelectedWithFreeform { choices, text }) => {
                if let Some(choice) = choices.first() {
                    content.insert(binding.key.clone(), Value::String(choice.clone()));
                }
                if let Some(other_key) = &binding.other_key {
                    content.insert(other_key.clone(), Value::String(text.clone()));
                }
            }
            (
                AnswerKind::MultiSelect {
                    min_items,
                    max_items,
                },
                QuestionAnswer::Selected { choices },
            ) => {
                check_bounds(&label, choices.len(), *min_items, *max_items, " selections")?;
                content.insert(
                    binding.key.clone(),
                    Value::Array(choices.iter().cloned().map(Value::String).collect()),
                );
            }
            (AnswerKind::MultiSelect { .. }, QuestionAnswer::Freeform { text }) => {
                let Some(other_key) = &binding.other_key else {
                    return Err(ProviderError::questionnaire_rejected(format!(
                        "{label} accepts only its choices."
                    )));
                };
                content.insert(other_key.clone(), Value::String(text.clone()));
            }
            (
                AnswerKind::MultiSelect {
                    min_items,
                    max_items,
                },
                QuestionAnswer::SelectedWithFreeform { choices, text },
            ) => {
                check_bounds(&label, choices.len(), *min_items, *max_items, " selections")?;
                content.insert(
                    binding.key.clone(),
                    Value::Array(choices.iter().cloned().map(Value::String).collect()),
                );
                if let Some(other_key) = &binding.other_key {
                    content.insert(other_key.clone(), Value::String(text.clone()));
                }
            }
            (
                AnswerKind::PlainString {
                    min_length,
                    max_length,
                },
                QuestionAnswer::Freeform { text },
            ) => {
                check_bounds(
                    &label,
                    text.chars().count(),
                    *min_length,
                    *max_length,
                    " characters",
                )?;
                content.insert(binding.key.clone(), Value::String(text.clone()));
            }
            (AnswerKind::Boolean, QuestionAnswer::Selected { choices }) => {
                let value = match choices.first().map(String::as_str) {
                    Some("true") => true,
                    Some("false") => false,
                    _ => {
                        return Err(ProviderError::questionnaire_rejected(format!(
                            "{label} must be Yes or No."
                        )));
                    }
                };
                content.insert(binding.key.clone(), Value::Bool(value));
            }
            (AnswerKind::Integer { minimum, maximum }, QuestionAnswer::Freeform { text }) => {
                let parsed = text.trim().parse::<i64>().map_err(|_| {
                    ProviderError::questionnaire_rejected(format!(
                        "{label} must be a whole number."
                    ))
                })?;
                check_bounds(&label, parsed, *minimum, *maximum, "")?;
                content.insert(binding.key.clone(), Value::Number(Number::from(parsed)));
            }
            (AnswerKind::Number { minimum, maximum }, QuestionAnswer::Freeform { text }) => {
                let parsed = text
                    .trim()
                    .parse::<f64>()
                    .ok()
                    .filter(|value| value.is_finite())
                    .ok_or_else(|| {
                        ProviderError::questionnaire_rejected(format!("{label} must be a number."))
                    })?;
                check_bounds(&label, parsed, *minimum, *maximum, "")?;
                let number = Number::from_f64(parsed).ok_or_else(|| {
                    ProviderError::questionnaire_rejected(format!(
                        "{label} must be a finite number."
                    ))
                })?;
                content.insert(binding.key.clone(), Value::Number(number));
            }
            _ => {
                return Err(ProviderError::questionnaire_rejected(format!(
                    "{label} does not accept that answer form."
                )));
            }
        }
    }
    Ok(content)
}

fn check_bounds<T: PartialOrd + Display>(
    label: &str,
    value: T,
    minimum: Option<T>,
    maximum: Option<T>,
    unit: &str,
) -> Result<(), ProviderError> {
    if let Some(min) = minimum
        && value < min
    {
        return Err(ProviderError::questionnaire_rejected(format!(
            "{label} must be at least {min}{unit}."
        )));
    }
    if let Some(max) = maximum
        && value > max
    {
        return Err(ProviderError::questionnaire_rejected(format!(
            "{label} must be at most {max}{unit}."
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn params(value: Value) -> CreateElicitationParams {
        serde_json::from_value(value).expect("valid CreateElicitationParams")
    }

    fn raise(requests: &ElicitationRequests, id: Value, value: Value) -> Questionnaire {
        match requests.handle(id, params(value)) {
            ElicitationHandling::Raise(questionnaire) => questionnaire,
            ElicitationHandling::Reject { code, message } => {
                panic!("expected Raise, got Reject({code}, {message})")
            }
            ElicitationHandling::Answer(response) => {
                panic!("expected Raise, got Answer({response:?})")
            }
        }
    }

    #[test]
    fn maps_all_supported_form_property_types_and_encodes_typed_content() {
        let requests = ElicitationRequests::new("acp-session".to_owned());
        let questionnaire = raise(
            &requests,
            json!("req-1"),
            json!({
                "sessionId": "acp-session",
                "mode": "form",
                "message": "Configure deployment",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "strategy": {
                            "type": "string",
                            "title": "Strategy",
                            "description": "Pick a rollout strategy",
                            "oneOf": [
                                { "const": "safe", "title": "Safe (Recommended)", "description": "Gradual" },
                                { "const": "fast", "title": "Fast" }
                            ]
                        },
                        "regions": {
                            "type": "array",
                            "title": "Regions",
                            "minItems": 1,
                            "maxItems": 2,
                            "items": {
                                "anyOf": [
                                    { "const": "us", "title": "US" },
                                    { "const": "eu", "title": "EU" },
                                    { "const": "ap", "title": "AP" }
                                ]
                            }
                        },
                        "name": {
                            "type": "string",
                            "title": "Release name",
                            "minLength": 2,
                            "maxLength": 16
                        },
                        "port": {
                            "type": "integer",
                            "title": "Port",
                            "minimum": 1024,
                            "maximum": 65535
                        },
                        "ratio": {
                            "type": "number",
                            "title": "Canary ratio",
                            "minimum": 0.0,
                            "maximum": 1.0
                        },
                        "dryRun": {
                            "type": "boolean",
                            "title": "Dry run?"
                        }
                    },
                    "required": ["strategy", "regions", "port", "dryRun"]
                }
            }),
        );

        assert_eq!(questionnaire.questions.len(), 6);
        assert_eq!(
            questionnaire.questions[0].title.as_deref(),
            Some("Strategy")
        );
        assert_eq!(questionnaire.questions[0].text, "Pick a rollout strategy");
        assert!(questionnaire.questions[0].choices[0].recommended);
        assert!(!questionnaire.questions[0].choices[1].recommended);
        assert!(questionnaire.questions[0].required);
        assert!(questionnaire.questions[1].multiple);
        assert!(!questionnaire.questions[2].required);
        assert!(questionnaire.questions[2].freeform);
        assert_eq!(questionnaire.questions[5].choices.len(), 2);

        let (request_id, response) = requests
            .take_answer(
                questionnaire.id,
                QuestionnaireSubmission::Answer {
                    answer: Answer {
                        questions: vec![
                            QuestionAnswer::Selected {
                                choices: vec!["safe".to_owned()],
                            },
                            QuestionAnswer::Selected {
                                choices: vec!["us".to_owned(), "eu".to_owned()],
                            },
                            QuestionAnswer::Omitted,
                            QuestionAnswer::Freeform {
                                text: "8080".to_owned(),
                            },
                            QuestionAnswer::Freeform {
                                text: "0.25".to_owned(),
                            },
                            QuestionAnswer::Selected {
                                choices: vec!["true".to_owned()],
                            },
                        ],
                    },
                },
                "Fake",
            )
            .expect("valid answer encodes");
        assert_eq!(request_id, json!("req-1"));
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            json!({
                "action": "accept",
                "content": {
                    "strategy": "safe",
                    "regions": ["us", "eu"],
                    "port": 8080,
                    "ratio": 0.25,
                    "dryRun": true
                }
            }),
            "omitted optional fields are not sent"
        );
    }

    #[test]
    fn folds_optional_companion_other_field_even_when_keys_are_not_adjacent() {
        let requests = ElicitationRequests::new("acp-session".to_owned());
        let schema = || {
            json!({
                "sessionId": "acp-session",
                "mode": "form",
                "message": "The agent has a question.",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "q1": {
                            "type": "string",
                            "title": "Favorite color?",
                            "oneOf": [
                                { "const": "1", "title": "(Recommended) Red" },
                                { "const": "2", "title": "Blue" }
                            ]
                        },
                        "q10": {
                            "type": "string",
                            "title": "Favorite shape?",
                            "oneOf": [
                                { "const": "1", "title": "Circle" },
                                { "const": "2", "title": "Square" }
                            ]
                        },
                        "q10_other": {
                            "type": "string",
                            "title": "Other"
                        },
                        "q1_other": {
                            "type": "string",
                            "title": "Other"
                        }
                    }
                }
            })
        };

        let q = raise(&requests, json!("1"), schema());
        assert_eq!(q.questions.len(), 2);
        assert_eq!(q.questions[0].id, "q1");
        assert_eq!(q.questions[0].text, "Favorite color?");
        assert!(q.questions[0].freeform);
        assert!(q.questions[0].combine_freeform);
        assert!(q.questions[0].choices[0].recommended);
        assert_eq!(q.questions[1].id, "q10");
        assert!(q.questions[1].freeform);

        let (_, response) = requests
            .take_answer(
                q.id,
                QuestionnaireSubmission::Answer {
                    answer: Answer {
                        questions: vec![
                            QuestionAnswer::Freeform {
                                text: "Green".to_owned(),
                            },
                            QuestionAnswer::SelectedWithFreeform {
                                choices: vec!["2".to_owned()],
                                text: "rounded".to_owned(),
                            },
                        ],
                    },
                },
                "Fake",
            )
            .unwrap();
        assert_eq!(
            serde_json::to_value(response).unwrap(),
            json!({
                "action": "accept",
                "content": {
                    "q1_other": "Green",
                    "q10": "2",
                    "q10_other": "rounded"
                }
            })
        );
    }

    #[test]
    fn validation_rejection_keeps_questionnaire_live_for_retry_and_uses_question_vocabulary() {
        let requests = ElicitationRequests::new("acp-session".to_owned());
        let q = raise(
            &requests,
            json!("1"),
            json!({
                "sessionId": "acp-session",
                "mode": "form",
                "message": "Port?",
                "requestedSchema": {
                    "type": "object",
                    "properties": {
                        "port": { "type": "integer", "minimum": 1024, "maximum": 65535 }
                    },
                    "required": ["port"]
                }
            }),
        );

        let rejected = requests
            .take_answer(
                q.id,
                QuestionnaireSubmission::Answer {
                    answer: Answer {
                        questions: vec![QuestionAnswer::Freeform {
                            text: "not-a-number".to_owned(),
                        }],
                    },
                },
                "Fake",
            )
            .expect_err("non-integer is rejected");
        assert!(rejected.is_questionnaire_rejected(), "{rejected}");
        assert!(rejected.to_string().contains("Question 1"), "{rejected}");

        let out_of_range = requests
            .take_answer(
                q.id,
                QuestionnaireSubmission::Answer {
                    answer: Answer {
                        questions: vec![QuestionAnswer::Freeform {
                            text: "80".to_owned(),
                        }],
                    },
                },
                "Fake",
            )
            .expect_err("out-of-range integer is rejected");
        assert!(out_of_range.is_questionnaire_rejected(), "{out_of_range}");

        let (_, accepted) = requests
            .take_answer(
                q.id,
                QuestionnaireSubmission::Answer {
                    answer: Answer {
                        questions: vec![QuestionAnswer::Freeform {
                            text: "3000".to_owned(),
                        }],
                    },
                },
                "Fake",
            )
            .expect("retry succeeds while request stays live");
        assert_eq!(
            serde_json::to_value(accepted).unwrap(),
            json!({ "action": "accept", "content": { "port": 3000 } })
        );
    }

    #[test]
    fn rejects_invalid_schema_types_and_cancels_unknown_property_types_or_foreign_scopes() {
        let requests = ElicitationRequests::new("acp-session".to_owned());

        assert!(matches!(
            requests.handle(
                json!("bad-type-1"),
                params(json!({
                    "sessionId": "acp-session",
                    "mode": "form",
                    "message": "Bad schema",
                    "requestedSchema": {
                        "type": 123,
                        "properties": { "name": { "type": "string" } }
                    }
                }))
            ),
            ElicitationHandling::Reject {
                code: INVALID_PARAMS,
                ..
            }
        ));

        assert!(matches!(
            requests.handle(
                json!("custom-1"),
                params(json!({
                    "sessionId": "acp-session",
                    "mode": "form",
                    "message": "Custom",
                    "requestedSchema": {
                        "type": "object",
                        "properties": {
                            "widget": { "type": "_vendor_color_picker" }
                        }
                    }
                }))
            ),
            ElicitationHandling::Answer(CreateElicitationResponse::Cancel)
        ));

        assert!(matches!(
            requests.handle(
                json!("req-scope-1"),
                params(json!({
                    "requestId": 7,
                    "mode": "form",
                    "message": "Outside session",
                    "requestedSchema": {
                        "type": "object",
                        "properties": { "name": { "type": "string" } }
                    }
                }))
            ),
            ElicitationHandling::Answer(CreateElicitationResponse::Cancel)
        ));
    }
}

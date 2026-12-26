//! `ComponentRegistry` impl.
//!
//! Split out of `schema.rs` in round 107; same code, own module.

use super::*;

impl ComponentRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self {
            schemas: BTreeMap::new(),
        }
    }

    /// Creates a registry pre-populated with the built-in component schemas:
    ///
    /// - `name`: `Text` up to [`MAX_STRING_BYTES`] (4096) bytes,
    /// - `visible`: `Bool`,
    /// - `transform`: `Transform`.
    ///
    /// The built-ins have no default value and `required == false`.
    #[must_use]
    pub fn with_builtins() -> Self {
        let mut schemas = BTreeMap::new();
        for (name, kind) in [
            (COMPONENT_NAME, ValueKind::text(MAX_STRING_BYTES)),
            (COMPONENT_VISIBLE, ValueKind::bool()),
            (COMPONENT_TRANSFORM, ValueKind::transform()),
        ] {
            schemas.insert(
                name.to_owned(),
                ComponentSchema {
                    name: name.to_owned(),
                    kind,
                    default: None,
                    required: false,
                },
            );
        }
        Self { schemas }
    }

    /// Registers a schema under its name.
    ///
    /// Fails without changing the registry when the definition is invalid
    /// (name rule, kind bounds, or a default value that fails its own schema),
    /// when the name is already registered, or when the registry is full
    /// ([`MAX_COMPONENT_SCHEMAS`]).
    pub fn register(&mut self, schema: ComponentSchema) -> Result<(), SchemaError> {
        schema.validate_definition()?;
        if self.schemas.contains_key(&schema.name) {
            return Err(SchemaError::Duplicate(schema.name));
        }
        if self.schemas.len() >= MAX_COMPONENT_SCHEMAS {
            return Err(SchemaError::LimitExceeded {
                what: "component schemas",
                limit: MAX_COMPONENT_SCHEMAS,
            });
        }
        self.schemas.insert(schema.name.clone(), schema);
        Ok(())
    }

    /// Removes a schema by name, returning it when it was present.
    pub fn remove(&mut self, name: &str) -> Option<ComponentSchema> {
        self.schemas.remove(name)
    }

    /// Borrows the schema registered under `name`.
    #[must_use]
    pub fn get(&self, name: &str) -> Option<&ComponentSchema> {
        self.schemas.get(name)
    }

    /// Whether a schema is registered under `name`.
    #[must_use]
    pub fn contains(&self, name: &str) -> bool {
        self.schemas.contains_key(name)
    }

    /// Number of registered schemas.
    #[must_use]
    pub fn len(&self) -> usize {
        self.schemas.len()
    }

    /// Whether no schema is registered.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.schemas.is_empty()
    }

    /// Registered schema names in ascending order.
    #[must_use]
    pub fn names(&self) -> Vec<&str> {
        self.schemas.keys().map(String::as_str).collect()
    }

    /// Iterates `(name, schema)` pairs in ascending name order.
    pub fn iter(&self) -> impl Iterator<Item = (&str, &ComponentSchema)> {
        self.schemas
            .iter()
            .map(|(name, schema)| (name.as_str(), schema))
    }

    /// Validates one value against the schema registered under `name`.
    ///
    /// An unregistered name yields [`SchemaError::Unregistered`] (with
    /// `entity: None`); a known schema applies its kind bounds and the generic
    /// value rules.
    pub fn validate_value(&self, name: &str, value: &ComponentValue) -> Result<(), SchemaError> {
        match self.schemas.get(name) {
            Some(schema) => schema.validate(value),
            None => Err(SchemaError::Unregistered {
                component: name.to_owned(),
                entity: None,
            }),
        }
    }

    /// Validates every component of every entity in `scene` in ascending
    /// entity-id and component-name order, without modifying the scene.
    ///
    /// Components with a registered schema are checked against it; errors
    /// carry the entity id and component name. Components without a schema are
    /// skipped when `allow_unknown` is `true` and reported as
    /// [`SchemaError::Unregistered`] (with the entity id) otherwise. Known
    /// components are always validated, even when `allow_unknown` is `true`.
    pub fn validate_scene(&self, scene: &Scene, allow_unknown: bool) -> Result<(), SchemaError> {
        for entity in scene.iter_entities() {
            for (name, value) in entity.components() {
                match self.schemas.get(name) {
                    Some(schema) => schema.validate_for(value, Some(entity.id()))?,
                    None if allow_unknown => {}
                    None => {
                        return Err(SchemaError::Unregistered {
                            component: name.clone(),
                            entity: Some(entity.id()),
                        })
                    }
                }
            }
        }
        Ok(())
    }

    /// Serializes the registry deterministically as `trit-component-schema 1`
    /// text.
    ///
    /// Schemas are written in ascending name order and the document always
    /// ends with a newline. An empty registry is exactly the header line plus
    /// newline. This method cannot fail; use [`ComponentRegistry::try_to_text`]
    /// to enforce [`MAX_TEXT_BYTES`].
    #[must_use]
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        out.push_str(COMPONENT_SCHEMA_HEADER);
        out.push('\n');
        for schema in self.schemas.values() {
            out.push_str("component ");
            out.push_str(&schema.name);
            out.push('\n');
            out.push_str("kind ");
            encode_kind(&schema.kind, &mut out);
            out.push('\n');
            out.push_str("default ");
            match &schema.default {
                Some(value) => encode_value(value, &mut out),
                None => out.push_str("none"),
            }
            out.push('\n');
            let _ = writeln!(out, "required {}", schema.required);
            out.push_str("end\n");
        }
        out
    }

    /// Like [`ComponentRegistry::to_text`], but rejects a document above
    /// [`MAX_TEXT_BYTES`].
    pub fn try_to_text(&self) -> Result<String, SchemaError> {
        let text = self.to_text();
        if text.len() > MAX_TEXT_BYTES {
            return Err(SchemaError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_TEXT_BYTES,
            });
        }
        Ok(text)
    }

    /// Parses a registry from `trit-component-schema 1` text.
    ///
    /// Parsing is strict: header, block structure (`component`, `kind`,
    /// `default`, `required`, `end`), valid and canonically written bounds,
    /// defaults that satisfy their own schema, ascending unique names, the
    /// schema count limit and trailing data are all validated before a
    /// registry is built.
    pub fn from_text(text: &str) -> Result<ComponentRegistry, SchemaError> {
        if text.len() > MAX_TEXT_BYTES {
            return Err(SchemaError::TextTooLarge {
                bytes: text.len(),
                limit: MAX_TEXT_BYTES,
            });
        }
        let lines = document_lines(text).map_err(map_codec_error)?;
        if lines.first().copied() != Some(COMPONENT_SCHEMA_HEADER) {
            return Err(schema_parse_error(
                1,
                format!("expected header {COMPONENT_SCHEMA_HEADER:?}"),
            ));
        }
        let mut registry = ComponentRegistry::new();
        let mut index = 1usize;
        let mut previous_name: Option<String> = None;
        while index < lines.len() {
            let component_line_no = index + 1;
            let line = lines[index];
            let Some(name) = line.strip_prefix("component ") else {
                return Err(schema_parse_error(
                    component_line_no,
                    format!("expected `component <name>`, found {line:?}"),
                ));
            };
            if registry.schemas.len() >= MAX_COMPONENT_SCHEMAS {
                return Err(schema_parse_error(
                    component_line_no,
                    format!("schema count exceeds the limit of {MAX_COMPONENT_SCHEMAS}"),
                ));
            }
            validate_component_name(name).map_err(|_| {
                schema_parse_error(
                    component_line_no,
                    format!("invalid component name {name:?}"),
                )
            })?;
            if let Some(previous) = &previous_name {
                if previous == name {
                    return Err(schema_parse_error(
                        component_line_no,
                        format!("duplicate component schema {name:?}"),
                    ));
                }
                if name < previous.as_str() {
                    return Err(schema_parse_error(
                        component_line_no,
                        format!(
                            "component schema names must be in ascending order; {name:?} follows {previous:?}"
                        ),
                    ));
                }
            }
            index += 1;

            let kind_line_no = index + 1;
            let kind_line = lines.get(index).copied().ok_or_else(|| {
                schema_parse_error(kind_line_no, format!("missing kind line for {name:?}"))
            })?;
            let kind_rest = kind_line.strip_prefix("kind ").ok_or_else(|| {
                schema_parse_error(
                    kind_line_no,
                    format!("expected `kind ...`, found {kind_line:?}"),
                )
            })?;
            let kind = parse_kind(kind_rest, kind_line_no)?;
            index += 1;

            let default_line_no = index + 1;
            let default_line = lines.get(index).copied().ok_or_else(|| {
                schema_parse_error(
                    default_line_no,
                    format!("missing default line for {name:?}"),
                )
            })?;
            let default_rest = default_line.strip_prefix("default ").ok_or_else(|| {
                schema_parse_error(
                    default_line_no,
                    format!("expected `default none|<value>`, found {default_line:?}"),
                )
            })?;
            let default = if default_rest == "none" {
                None
            } else {
                if default_rest.is_empty() {
                    return Err(schema_parse_error(default_line_no, "missing default value"));
                }
                let value =
                    parse_value_full(default_rest, default_line_no).map_err(map_codec_error)?;
                Some(value)
            };
            index += 1;

            let required_line_no = index + 1;
            let required_line = lines.get(index).copied().ok_or_else(|| {
                schema_parse_error(
                    required_line_no,
                    format!("missing required line for {name:?}"),
                )
            })?;
            let required = match required_line.strip_prefix("required ") {
                Some("true") => true,
                Some("false") => false,
                _ => {
                    return Err(schema_parse_error(
                        required_line_no,
                        format!(
                            "expected `required true` or `required false`, found {required_line:?}"
                        ),
                    ))
                }
            };
            index += 1;

            let end_line_no = index + 1;
            match lines.get(index).copied() {
                Some("end") => index += 1,
                Some(other) => {
                    return Err(schema_parse_error(
                        end_line_no,
                        format!("expected `end` to close schema {name:?}, found {other:?}"),
                    ))
                }
                None => {
                    return Err(schema_parse_error(
                        end_line_no,
                        format!("unterminated schema block for {name:?} (missing end)"),
                    ))
                }
            }

            let schema = ComponentSchema {
                name: name.to_owned(),
                kind,
                default,
                required,
            };
            if let Some(value) = &schema.default {
                schema.validate(value).map_err(|error| {
                    schema_parse_error(
                        default_line_no,
                        format!("default value does not satisfy its schema: {error}"),
                    )
                })?;
            }
            previous_name = Some(schema.name.clone());
            registry.schemas.insert(schema.name.clone(), schema);
        }
        Ok(registry)
    }
}

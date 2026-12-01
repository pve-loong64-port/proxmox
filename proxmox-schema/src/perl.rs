//! Helpers for serializing schemas to perl.

use serde::Serialize;

use crate::{OneOfVariantList, Schema};

#[derive(Serialize)]
struct PropertyEntrySerializer {
    #[serde(flatten)]
    schema: &'static Schema,
    #[serde(skip_serializing_if = "is_zero")]
    optional: u32,
    #[serde(skip_serializing_if = "is_false")]
    default_key: bool,
}

#[inline]
fn is_false(v: &bool) -> bool {
    !*v
}

#[inline]
fn is_zero(v: &u32) -> bool {
    *v == 0
}

#[derive(Serialize)]
struct PropertyAliasEntrySerializer {
    alias: &'static str,
}

#[derive(Serialize)]
struct KeyAliasEntrySerializer {
    #[serde(rename = "keyAlias")]
    key_alias: &'static str,
    alias: &'static str,
}

/// Helper to serialize object schemas the way perl expects them.
pub(crate) struct ObjectSchemaPropertiesSerializer<'a> {
    pub properties: crate::schema::SchemaPropertyMap,
    pub default_key: Option<&'static str>,
    pub property_aliases: crate::schema::PropertyAliasMap,
    pub key_alias_info: &'a Option<crate::schema::KeyAliasInfo>,
}

impl Serialize for ObjectSchemaPropertiesSerializer<'_> {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.properties.len()))?;

        for (name, optional, schema) in self.properties {
            map.serialize_entry(
                name,
                &PropertyEntrySerializer {
                    schema: *schema,
                    optional: *optional as u32,
                    default_key: self.default_key == Some(name),
                },
            )?;
        }

        for (name, alias) in self.property_aliases {
            map.serialize_entry(name, &PropertyAliasEntrySerializer { alias })?;
        }

        if let Some(key_alias_info) = &self.key_alias_info {
            for name in key_alias_info.values {
                map.serialize_entry(
                    name,
                    &KeyAliasEntrySerializer {
                        key_alias: key_alias_info.key_alias,
                        alias: key_alias_info.alias,
                    },
                )?;
            }
        }

        map.end()
    }
}

pub(crate) struct OneOfVariantListSerializer(pub &'static OneOfVariantList);

impl Serialize for OneOfVariantListSerializer {
    fn serialize<S>(&self, serializer: S) -> Result<S::Ok, S::Error>
    where
        S: serde::Serializer,
    {
        use serde::ser::SerializeSeq;

        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for (instance_type, schema) in self.0 {
            seq.serialize_element(&OneOfVariantEntrySerializer {
                instance_type,
                schema,
            })?;
        }
        seq.end()
    }
}

#[derive(Serialize)]
struct OneOfVariantEntrySerializer {
    #[serde(rename = "instance-type")]
    instance_type: &'static str,

    #[serde(flatten)]
    schema: &'static Schema,
}

#[test]
fn test_perl_schemas() {
    use serde_json::json;

    assert_eq!(
        serde_json::to_value(&Schema::Null).expect("failed to serialize null schema"),
        json!({"type": "null"}),
        "NULL schema serializes correctly",
    );

    const SIMPLE_A_B_OBJ_SCHEMA: Schema = ObjectSchema::new(
        "Simple A B",
        &[
            ("a", false, &StringSchema::new("String A").schema()),
            ("b", true, &StringSchema::new("Optional String B").schema()),
        ],
    )
    .schema();

    let a_b_properties = json!({
        "a": {
            "type": "string",
            "description": "String A",
        },
        "b": {
            "type": "string",
            "description": "Optional String B",
            "optional": 1,
        },
    });
    let a_b_schema = json!({
        "type": "object",
        "additionalProperties": 0,
        "description": "Simple A B",
        "properties": &a_b_properties,
    });

    const SIMPLE_C_D_OBJ_SCHEMA: Schema = ObjectSchema::new(
        "Simple C D",
        &[
            ("c", true, &StringSchema::new("Optional String C").schema()),
            ("d", false, &StringSchema::new("String D").schema()),
        ],
    )
    .schema();

    let c_d_properties = json!({
        "c": {
            "type": "string",
            "optional": 1,
            "description": "Optional String C",
        },
        "d": {
            "type": "string",
            "description": "String D",
        },
    });

    use crate::BooleanSchema;
    assert_eq!(
        serde_json::to_value(&Schema::Boolean(BooleanSchema::new("A boolean")))
            .expect("failed to serialize boolean schema"),
        json!({
            "type": "boolean",
            "description": "A boolean",
        }),
        "boolean schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &BooleanSchema::new("A boolean with a default")
                .default(true)
                .schema()
        )
        .expect("failed to serialize boolean schema with default"),
        json!({
            "type": "boolean",
            "description": "A boolean with a default",
            "default": true,
        }),
        "boolean schema serializes correctly",
    );

    use crate::IntegerSchema;
    assert_eq!(
        serde_json::to_value(&IntegerSchema::new("An integer").schema())
            .expect("failed to serialize integer schema"),
        json!({
            "type": "integer",
            "description": "An integer",
        }),
        "integer schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &IntegerSchema::new("An integer with a default")
                .default(3)
                .schema()
        )
        .expect("failed to serialize integer schema with a default"),
        json!({
            "type": "integer",
            "description": "An integer with a default",
            "default": 3,
        }),
        "integer schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &IntegerSchema::new("An integer with a minimum")
                .minimum(4)
                .schema()
        )
        .expect("failed to serialize integer schema with a minimum"),
        json!({
            "type": "integer",
            "description": "An integer with a minimum",
            "minimum": 4,
        }),
        "integer schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &IntegerSchema::new("An integer with max+min")
                .minimum(5)
                .maximum(9)
                .schema()
        )
        .expect("failed to serialize integer schema with a minimum and maximum"),
        json!({
            "type": "integer",
            "description": "An integer with max+min",
            "minimum": 5,
            "maximum": 9,
        }),
        "integer schema serializes correctly",
    );

    use crate::NumberSchema;
    assert_eq!(
        serde_json::to_value(&NumberSchema::new("A number").schema())
            .expect("failed to serialize number schema"),
        json!({
            "type": "number",
            "description": "A number",
        }),
        "number schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &NumberSchema::new("A number with a default")
                .default(3.3)
                .schema()
        )
        .expect("failed to serialize number schema with a default"),
        json!({
            "type": "number",
            "description": "A number with a default",
            "default": 3.3,
        }),
        "number schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &NumberSchema::new("A number with a minimum")
                .minimum(4.9)
                .schema()
        )
        .expect("failed to serialize number schema with a minimum"),
        json!({
            "type": "number",
            "description": "A number with a minimum",
            "minimum": 4.9,
        }),
        "number schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &NumberSchema::new("A number with max+min")
                .minimum(5.5)
                .maximum(9.5)
                .schema()
        )
        .expect("failed to serialize number schema with a minimum and maximum"),
        json!({
            "type": "number",
            "description": "A number with max+min",
            "minimum": 5.5,
            "maximum": 9.5,
        }),
        "number schema serializes correctly",
    );

    use crate::StringSchema;
    assert_eq!(
        serde_json::to_value(&StringSchema::new("A string").schema())
            .expect("failed to serialize string schema"),
        json!({
            "type": "string",
            "description": "A string",
        }),
        "string schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &StringSchema::new("A string with limits")
                .min_length(3)
                .max_length(22)
                .schema()
        )
        .expect("failed to serialize string schema with limits"),
        json!({
            "type": "string",
            "description": "A string with limits",
            "minLength": 3,
            "maxLength": 22,
        }),
        "string schema with limits serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &StringSchema::new("A multiline string")
                .multiline(true)
                .schema()
        )
        .expect("failed to serialize multiline string"),
        json!({
            "type": "string",
            "description": "A multiline string",
            "multiline": 1,
        }),
        "multiline string schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(
            &StringSchema::new("A sensitive string")
                .sensitive(true)
                .schema()
        )
        .expect("failed to serialize sensitive string"),
        json!({
            "type": "string",
            "description": "A sensitive string",
            "sensitive": 1,
        }),
        "sensitive string schema serializes correctly",
    );
    use crate::{ApiStringFormat, EnumEntry};
    assert_eq!(
        serde_json::to_value({
            const SCHEMA: &Schema = &StringSchema::new("An enum string")
                .format(&ApiStringFormat::Enum(&[
                    EnumEntry::new("foo", "string 'foo'"),
                    EnumEntry::new("bar", "string 'bar'"),
                ]))
                .schema();
            &SCHEMA
        })
        .expect("failed to serialize enum string"),
        json!({
            "type": "string",
            "description": "An enum string",
            "enum": [ "foo", "bar" ],
        }),
        "enum string schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value({
            const_regex! {
                REGEX = r"^(foo|bar)$";
            }

            const SCHEMA: &Schema = &StringSchema::new("A pattern string")
                .format(&ApiStringFormat::Pattern(&REGEX))
                .schema();
            &SCHEMA
        })
        .expect("failed to serialize pattern string"),
        json!({
            "type": "string",
            "description": "A pattern string",
            "pattern": r"^(foo|bar)$",
        }),
        "pattern string schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value({
            const SCHEMA: &Schema = &StringSchema::new("A pattern string")
                .format(&ApiStringFormat::PropertyString(&SIMPLE_A_B_OBJ_SCHEMA))
                .schema();
            &SCHEMA
        })
        .expect("failed to serialize property string schema"),
        json!({
            "type": "string",
            "description": "A pattern string",
            "format": &a_b_properties,
            "typetext": "[a=<string> [,b=<string>]]",
        }),
        "pattern string schema serializes correctly",
    );

    use crate::ObjectSchema;
    assert_eq!(
        serde_json::to_value(&ObjectSchema::new("An object", &[]).schema())
            .expect("failed to serialize object schema"),
        json!({
            "type": "object",
            "description": "An object",
            "additionalProperties": 0,
            "properties": {},
        }),
        "object schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value(&SIMPLE_A_B_OBJ_SCHEMA).expect("failed to serialize object schema"),
        a_b_schema,
        "object schema serializes correctly",
    );

    use crate::ArraySchema;
    assert_eq!(
        serde_json::to_value({
            const SCHEMA: Schema =
                ArraySchema::new("An array", &StringSchema::new("A string").schema()).schema();
            &SCHEMA
        })
        .expect("failed to serialize array schema"),
        json!({
            "type": "array",
            "description": "An array",
            "items": {
                "type": "string",
                "description": "A string",
            },
        }),
        "array schema serializes correctly",
    );
    assert_eq!(
        serde_json::to_value({
            const SCHEMA: Schema = ArraySchema::new(
                "An array with limits",
                &IntegerSchema::new("An integer").schema(),
            )
            .min_length(5)
            .max_length(9)
            .schema();
            &SCHEMA
        })
        .expect("failed to serialize array schema with limits"),
        json!({
            "type": "array",
            "description": "An array with limits",
            "minLength": 5,
            "maxLength": 9,
            "items": {
                "type": "integer",
                "description": "An integer",
            },
        }),
        "array schema serializes correctly",
    );

    use crate::AllOfSchema;
    assert_eq!(
        serde_json::to_value({
            const SCHEMA: Schema = AllOfSchema::new(
                "AllOf Schema",
                &[
                    &ObjectSchema::new(
                        "Object 1",
                        &[("field-1", true, &StringSchema::new("A string").schema())],
                    )
                    .schema(),
                    &ObjectSchema::new(
                        "Object 2",
                        &[(
                            "field-2",
                            true,
                            &StringSchema::new("Another string").schema(),
                        )],
                    )
                    .schema(),
                ],
            )
            .schema();
            &SCHEMA
        })
        .expect("failed to serialize allOf schema"),
        json!({
            "type": "object",
            "description": "AllOf Schema",
            "allOf": [
                {
                    "type": "object",
                    "description": "Object 1",
                    "additionalProperties": 0,
                    "properties": {
                        "field-1": {
                            "type": "string",
                            "optional": 1,
                            "description": "A string",
                        },
                    },
                },
                {
                    "type": "object",
                    "description": "Object 2",
                    "additionalProperties": 0,
                    "properties": {
                        "field-2": {
                            "type": "string",
                            "optional": 1,
                            "description": "Another string",
                        },
                    },
                },
            ],
        }),
        "allOf schema serializes correctly",
    );

    use crate::OneOfSchema;
    assert_eq!(
        serde_json::to_value({
            const SCHEMA: Schema = OneOfSchema::new(
                "OneOf Schema",
                &(
                    "ty",
                    false,
                    &StringSchema::new("'foo' or 'bar'")
                        .format(&ApiStringFormat::Enum(&[
                            EnumEntry::new("foo", "Type is foo"),
                            EnumEntry::new("bar", "Type is bar"),
                        ]))
                        .schema(),
                ),
                &[
                    ("bar", &SIMPLE_C_D_OBJ_SCHEMA),
                    ("foo", &SIMPLE_A_B_OBJ_SCHEMA),
                ],
            )
            .schema();
            &SCHEMA
        })
        .expect("failed to serialize oneOf schema"),
        json!({
            "type": "object",
            "description": "OneOf Schema",
            "type-property": "ty",
            "type-property-schema": {
                "type": "string",
                "description": "'foo' or 'bar'",
                "enum": [ "foo", "bar" ],
            },
            "oneOf": [
                {
                    "instance-type": "bar",
                    "type": "object",
                    "additionalProperties": 0,
                    "description": "Simple C D",
                    "properties": &c_d_properties,
                },
                {
                    "instance-type": "foo",
                    "type": "object",
                    "additionalProperties": 0,
                    "description": "Simple A B",
                    "properties": &a_b_properties,
                },
            ],
        }),
        "oneOf schema serializes correctly",
    );
}

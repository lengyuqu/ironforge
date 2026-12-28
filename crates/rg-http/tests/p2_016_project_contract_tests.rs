//! Live OpenAPI contract for numeric planning fields and item queries.

use serde_json::Value;

#[test]
fn planning_number_and_boolean_query_are_in_openapi() {
    let doc: Value = serde_json::from_str(&rg_http::openapi::openapi_spec()).unwrap();
    let schemas = &doc["components"]["schemas"];
    assert!(schemas["FieldKind"]["enum"]
        .as_array()
        .unwrap()
        .contains(&serde_json::json!("number")));
    for capability in ["project_number_fields", "project_item_boolean_query"] {
        assert_eq!(
            schemas["ProjectCapabilities"]["properties"][capability]["type"],
            "boolean"
        );
    }
    for schema in ["UpdateItemPlanning", "ProjectItemResponse", "UpdateDraft"] {
        let description = schemas[schema]["properties"]["field_values"]["description"]
            .as_str()
            .unwrap_or_else(|| panic!("{schema} needs a field_values description"));
        assert!(description.contains("decimal strings"));
    }
    let params = doc["paths"]["/projects/{id}/items"]["get"]["parameters"]
        .as_array()
        .unwrap();
    let query = params
        .iter()
        .find(|param| param["name"] == "query")
        .unwrap();
    let description = query["description"].as_str().unwrap();
    assert!(description.contains("then AND, then OR") && description.contains("field:KEY:VALUE"));
}

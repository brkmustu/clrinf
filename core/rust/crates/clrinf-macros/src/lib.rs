//! Compile-time CRUD DTO, entity wiring, and route metadata macro for Rust.

use proc_macro::TokenStream;
use quote::{format_ident, quote};
use syn::{Data, DeriveInput, Fields, LitStr, parse_macro_input};

const CANONICAL_OPS: &[&str] = &["create", "get_by_id", "get_list", "update", "delete"];

fn canonical_op(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "create" => Some("create"),
        "get_by_id" | "getbyid" => Some("get_by_id"),
        "get_list" | "getlist" => Some("get_list"),
        "update" => Some("update"),
        "delete" => Some("delete"),
        _ => None,
    }
}

fn to_snake_case(pascal: &str) -> String {
    let mut out = String::new();
    for (i, ch) in pascal.chars().enumerate() {
        if ch.is_uppercase() {
            if i > 0 {
                out.push('_');
            }
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
        } else {
            out.push(ch);
        }
    }
    out
}

fn pluralize_snake(pascal: &str) -> String {
    let snake = to_snake_case(pascal);
    if snake.ends_with('s') {
        format!("{snake}es")
    } else if let Some(stem) = snake.strip_suffix('y') {
        if !stem.ends_with(['a', 'e', 'i', 'o', 'u']) {
            return format!("{stem}ies");
        }
        format!("{snake}s")
    } else {
        format!("{snake}s")
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum StorageMode {
    #[default]
    Json,
    Columns,
}

fn bare_ident_name(ident: &syn::Ident) -> String {
    let raw = ident.to_string();
    raw.strip_prefix("r#").unwrap_or(&raw).to_string()
}

#[proc_macro_derive(ClrinfCrud, attributes(clrinf_crud, crud_ignore, crud_version))]
pub fn derive_clrinf_crud(input: TokenStream) -> TokenStream {
    let input = parse_macro_input!(input as DeriveInput);
    match expand(&input) {
        Ok(tokens) => tokens.into(),
        Err(err) => err.to_compile_error().into(),
    }
}

fn expand(input: &DeriveInput) -> syn::Result<proc_macro2::TokenStream> {
    let ident = &input.ident;
    let ident_str = ident.to_string();

    let Data::Struct(ref data_struct) = input.data else {
        return Err(syn::Error::new_spanned(
            ident,
            "#[derive(ClrinfCrud)] only supports structs",
        ));
    };
    let Fields::Named(ref named_fields) = data_struct.fields else {
        return Err(syn::Error::new_spanned(
            ident,
            "#[derive(ClrinfCrud)] requires named struct fields",
        ));
    };

    let mut route: Option<String> = None;
    let mut id_name = "id".to_string();
    let mut tenant_name = "tenant_id".to_string();
    let mut skipped: Vec<&'static str> = Vec::new();
    let mut storage = StorageMode::Json;
    let mut table: Option<String> = None;
    let mut parsql_path: Option<syn::Path> = None;

    for attr in &input.attrs {
        if !attr.path().is_ident("clrinf_crud") {
            continue;
        }
        attr.parse_nested_meta(|meta| {
            if meta.path.is_ident("route") {
                let s: LitStr = meta.value()?.parse()?;
                route = Some(s.value());
                Ok(())
            } else if meta.path.is_ident("id") {
                let s: LitStr = meta.value()?.parse()?;
                id_name = s.value();
                Ok(())
            } else if meta.path.is_ident("tenant") {
                let s: LitStr = meta.value()?.parse()?;
                tenant_name = s.value();
                Ok(())
            } else if meta.path.is_ident("storage") {
                let s: LitStr = meta.value()?.parse()?;
                match s.value().as_str() {
                    "json" => storage = StorageMode::Json,
                    "columns" => storage = StorageMode::Columns,
                    other => {
                        return Err(syn::Error::new_spanned(
                            s,
                            format!(
                                "unknown storage mode '{other}'; expected \"json\" or \"columns\""
                            ),
                        ));
                    }
                }
                Ok(())
            } else if meta.path.is_ident("table") {
                let s: LitStr = meta.value()?.parse()?;
                let val = s.value();
                if val.trim().is_empty() {
                    return Err(syn::Error::new_spanned(s, "table name cannot be empty"));
                }
                table = Some(val);
                Ok(())
            } else if meta.path.is_ident("parsql") {
                let s: LitStr = meta.value()?.parse()?;
                let parsed: syn::Path = syn::parse_str(&s.value()).map_err(|e| {
                    syn::Error::new_spanned(
                        &s,
                        format!("invalid parsql module path '{}': {e}", s.value()),
                    )
                })?;
                parsql_path = Some(parsed);
                Ok(())
            } else if meta.path.is_ident("skip") {
                meta.parse_nested_meta(|nested| {
                    let Some(op_ident) = nested.path.get_ident() else {
                        return Err(nested.error("expected operation identifier inside skip(...)"));
                    };
                    let raw = op_ident.to_string();
                    let Some(canon) = canonical_op(&raw) else {
                        return Err(nested.error(format!(
                            "unknown CRUD operation '{raw}'; expected create, get_by_id, get_list, update, or delete"
                        )));
                    };
                    if !skipped.contains(&canon) {
                        skipped.push(canon);
                    }
                    Ok(())
                })
            } else {
                Err(meta.error(
                    "unknown #[clrinf_crud] key; expected route, id, tenant, skip(...), storage, table, or parsql",
                ))
            }
        })?;
    }

    let route_prefix = route.unwrap_or_else(|| format!("/api/{}", pluralize_snake(&ident_str)));

    let mut id_field: Option<&syn::Field> = None;
    let mut tenant_field: Option<&syn::Field> = None;
    let mut version_field: Option<&syn::Field> = None;
    let mut dto_fields: Vec<&syn::Field> = Vec::new();
    let mut ignored_fields: Vec<&syn::Field> = Vec::new();

    for field in &named_fields.named {
        let fname = field
            .ident
            .as_ref()
            .expect("named field always has ident")
            .to_string();
        let is_version = field
            .attrs
            .iter()
            .any(|a| a.path().is_ident("crud_version"));
        let is_ignored = field.attrs.iter().any(|a| a.path().is_ident("crud_ignore"));

        if fname == id_name {
            id_field = Some(field);
        } else if fname == tenant_name {
            tenant_field = Some(field);
        } else if is_version {
            if version_field.is_some() {
                return Err(syn::Error::new_spanned(
                    field,
                    "Only one #[crud_version] field is supported per struct",
                ));
            }
            version_field = Some(field);
        } else if is_ignored {
            ignored_fields.push(field);
        } else {
            dto_fields.push(field);
        }
    }

    let Some(id_f) = id_field else {
        return Err(syn::Error::new_spanned(
            ident,
            format!("Struct '{ident_str}' is missing required ID field '{id_name}'"),
        ));
    };
    let Some(tenant_f) = tenant_field else {
        return Err(syn::Error::new_spanned(
            ident,
            format!("Struct '{ident_str}' is missing required tenant field '{tenant_name}'"),
        ));
    };

    let id_ident = id_f.ident.as_ref().unwrap();
    let id_ty = &id_f.ty;
    let tenant_ident = tenant_f.ident.as_ref().unwrap();

    let create_dto_ident = format_ident!("Create{}Request", ident);
    let update_dto_ident = format_ident!("Update{}Request", ident);

    let dto_struct_fields = dto_fields.iter().map(|f| {
        let fi = f.ident.as_ref().unwrap();
        let ft = &f.ty;
        quote! { pub #fi: #ft }
    });
    let dto_struct_fields_u = dto_struct_fields.clone();

    let dto_param = if dto_fields.is_empty() {
        quote! { _dto }
    } else {
        quote! { dto }
    };

    let create_assigns = dto_fields.iter().map(|f| {
        let fi = f.ident.as_ref().unwrap();
        quote! { #fi: dto.#fi }
    });
    let ignored_assigns = ignored_fields.iter().map(|f| {
        let fi = f.ident.as_ref().unwrap();
        quote! { #fi: ::core::default::Default::default() }
    });
    let version_assigns = version_field.iter().map(|f| {
        let fi = f.ident.as_ref().unwrap();
        quote! { #fi: 1 as _ }
    });
    let version_methods = version_field.map(|f| {
        let fi = f.ident.as_ref().unwrap();
        quote! {
            fn version(&self) -> ::core::option::Option<i64> {
                ::core::option::Option::Some(self.#fi as i64)
            }

            fn set_version(&mut self, version: i64) {
                self.#fi = version as _;
            }
        }
    });
    let update_assigns = dto_fields.iter().map(|f| {
        let fi = f.ident.as_ref().unwrap();
        quote! { self.#fi = dto.#fi; }
    });

    let active_ops: Vec<&'static str> = CANONICAL_OPS
        .iter()
        .copied()
        .filter(|op| !skipped.contains(op))
        .collect();

    let columns_tokens = if storage == StorageMode::Columns {
        let table_name = table.unwrap_or_else(|| pluralize_snake(&ident_str));
        let parsql_mod: syn::Path =
            parsql_path.unwrap_or_else(|| syn::parse_quote!(::parsql::prelude));
        let tenant_ty = &tenant_f.ty;
        let id_col = bare_ident_name(id_ident);
        let tenant_col = bare_ident_name(tenant_ident);
        let where_clause = format!("{id_col} = :{id_col} AND {tenant_col} = :{tenant_col}");

        let insert_ident = format_ident!("Insert{}", ident);
        let get_by_id_ident = format_ident!("Get{}ById", ident);
        let update_row_ident = format_ident!("Update{}Row", ident);
        let delete_row_ident = format_ident!("Delete{}Row", ident);
        let filter_ident = format_ident!("{}Filter", ident);

        let payload_fields: Vec<_> = dto_fields
            .iter()
            .map(|f| {
                let fi = f.ident.as_ref().unwrap();
                let ft = &f.ty;
                quote! { pub #fi: #ft }
            })
            .collect();
        let insert_version_field = version_field.map(|f| {
            let fi = f.ident.as_ref().unwrap();
            let ft = &f.ty;
            quote! { pub #fi: #ft }
        });
        let update_version_field = version_field.map(|f| {
            let fi = f.ident.as_ref().unwrap();
            let ft = &f.ty;
            quote! {
                #[version]
                pub #fi: #ft
            }
        });
        let update_cols: String = dto_fields
            .iter()
            .map(|f| bare_ident_name(f.ident.as_ref().unwrap()))
            .collect::<Vec<_>>()
            .join(", ");
        let update_attr = if update_cols.is_empty() {
            quote!()
        } else {
            quote!(#[update(#update_cols)])
        };

        quote! {
            impl #ident {
                pub const STORAGE_MODE: &'static str = "columns";
                pub const TABLE_NAME: &'static str = #table_name;
            }

            #[derive(Debug, Clone, #parsql_mod::Insertable, #parsql_mod::SqlParams)]
            #[table(#table_name)]
            pub struct #insert_ident {
                pub #id_ident: #id_ty,
                pub #tenant_ident: #tenant_ty,
                #(#payload_fields,)*
                #insert_version_field
            }

            #[derive(Debug, Clone, #parsql_mod::Queryable, #parsql_mod::SqlParams)]
            #[table(#table_name)]
            #[result(#ident)]
            #[scope(#tenant_col)]
            #[where_clause(#where_clause)]
            pub struct #get_by_id_ident {
                pub #id_ident: #id_ty,
                pub #tenant_ident: #tenant_ty,
            }

            #[derive(Debug, Clone, #parsql_mod::Updateable, #parsql_mod::UpdateParams)]
            #[table(#table_name)]
            #update_attr
            #[scope(#tenant_col)]
            #[where_clause(#where_clause)]
            pub struct #update_row_ident {
                pub #id_ident: #id_ty,
                pub #tenant_ident: #tenant_ty,
                #(#payload_fields,)*
                #update_version_field
            }

            #[derive(Debug, Clone, #parsql_mod::Deletable, #parsql_mod::SqlParams)]
            #[table(#table_name)]
            #[scope(#tenant_col)]
            #[where_clause(#where_clause)]
            pub struct #delete_row_ident {
                pub #id_ident: #id_ty,
                pub #tenant_ident: #tenant_ty,
            }

            #[derive(Debug, Clone, #parsql_mod::Filterable)]
            #[table(#table_name)]
            #[result(#ident)]
            pub struct #filter_ident {
                #[scope]
                pub #tenant_ident: #tenant_ty,
            }
        }
    } else {
        quote!()
    };

    Ok(quote! {
        #[derive(Debug, Clone, ::serde::Serialize, ::serde::Deserialize)]
        pub struct #create_dto_ident {
            #(#dto_struct_fields,)*
        }

        #[derive(Debug, Clone, ::serde::Serialize, ::serde::Deserialize)]
        pub struct #update_dto_ident {
            #(#dto_struct_fields_u,)*
        }

        impl ::clrinf_core::crud::CrudEntity for #ident {
            type Id = #id_ty;

            fn id(&self) -> Self::Id {
                self.#id_ident.clone()
            }

            fn set_id(&mut self, id: Self::Id) {
                self.#id_ident = id;
            }

            fn tenant_id(&self) -> &str {
                self.#tenant_ident.as_str()
            }

            fn set_tenant_id(&mut self, tenant_id: String) {
                self.#tenant_ident = tenant_id;
            }

            #version_methods
        }

        impl ::clrinf_core::crud::CrudMetadata for #ident {
            type CreateDto = #create_dto_ident;
            type UpdateDto = #update_dto_ident;

            const ENTITY_NAME: &'static str = #ident_str;
            const ROUTE_PREFIX: &'static str = #route_prefix;
            const OPERATIONS: &'static [&'static str] = &[#(#active_ops),*];
            const SKIPPED_OPERATIONS: &'static [&'static str] = &[#(#skipped),*];

            fn from_create(id: Self::Id, tenant_id: String, #dto_param: Self::CreateDto) -> Self {
                Self {
                    #id_ident: id,
                    #tenant_ident: tenant_id,
                    #(#create_assigns,)*
                    #(#ignored_assigns,)*
                    #(#version_assigns,)*
                }
            }

            fn apply_update(&mut self, #dto_param: Self::UpdateDto) {
                #(#update_assigns)*
            }
        }

        #columns_tokens
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_json_storage_mode_preserves_existing_expansion() {
        let input: DeriveInput = syn::parse_str(
            r#"
            #[clrinf_crud(route = "/api/items")]
            pub struct Item {
                pub id: String,
                pub tenant_id: String,
                pub title: String,
                #[crud_ignore]
                pub internal_note: String,
            }
            "#,
        )
        .unwrap();

        let expanded = expand(&input).unwrap().to_string();
        assert!(expanded.contains("struct CreateItemRequest"));
        assert!(expanded.contains("struct UpdateItemRequest"));
        assert!(expanded.contains("CrudEntity for Item"));
        assert!(expanded.contains("CrudMetadata for Item"));
        assert!(!expanded.contains("STORAGE_MODE"));
        assert!(!expanded.contains("TABLE_NAME"));
        assert!(!expanded.contains("InsertItem"));
        assert!(!expanded.contains("GetItemById"));
        assert!(!expanded.contains("UpdateItemRow"));
        assert!(!expanded.contains("DeleteItemRow"));
        assert!(!expanded.contains("ItemFilter"));

        let explicit_json: DeriveInput = syn::parse_str(
            r#"
            #[clrinf_crud(storage = "json")]
            pub struct Item {
                pub id: String,
                pub tenant_id: String,
                pub title: String,
            }
            "#,
        )
        .unwrap();
        let explicit_expanded = expand(&explicit_json).unwrap().to_string();
        assert!(!explicit_expanded.contains("STORAGE_MODE"));
        assert!(!explicit_expanded.contains("InsertItem"));
    }

    #[test]
    fn columns_storage_mode_emits_constants_and_parsql_companions() {
        let input: DeriveInput = syn::parse_str(
            r#"
            #[clrinf_crud(storage = "columns", table = "billing_orders", parsql = "::parsql::sqlite")]
            pub struct Order {
                pub id: String,
                pub tenant_id: String,
                pub title: String,
                pub total_cents: i64,
                #[crud_version]
                pub version: i64,
                #[crud_ignore]
                pub transient_cache: String,
            }
            "#,
        )
        .unwrap();

        let expanded = expand(&input).unwrap().to_string();
        assert!(expanded.contains("pub const STORAGE_MODE : & 'static str = \"columns\""));
        assert!(expanded.contains("pub const TABLE_NAME : & 'static str = \"billing_orders\""));

        // InsertOrder
        assert!(expanded.contains(":: parsql :: sqlite :: Insertable"));
        assert!(expanded.contains(":: parsql :: sqlite :: SqlParams"));
        assert!(expanded.contains("pub struct InsertOrder"));

        // GetOrderById
        assert!(expanded.contains(":: parsql :: sqlite :: Queryable"));
        assert!(expanded.contains("pub struct GetOrderById"));

        // UpdateOrderRow with #[version] and #[update(...)]
        assert!(expanded.contains(":: parsql :: sqlite :: Updateable"));
        assert!(expanded.contains(":: parsql :: sqlite :: UpdateParams"));
        assert!(expanded.contains("# [update (\"title, total_cents\")]"));
        assert!(expanded.contains("pub struct UpdateOrderRow"));
        assert!(expanded.contains("# [version] pub version : i64"));

        // DeleteOrderRow
        assert!(expanded.contains(":: parsql :: sqlite :: Deletable"));
        assert!(expanded.contains("pub struct DeleteOrderRow"));

        // OrderFilter with #[scope] on non-Option tenant_id
        assert!(expanded.contains(":: parsql :: sqlite :: Filterable"));
        assert!(expanded.contains("# [result (Order)]"));
        assert!(expanded.contains("pub struct OrderFilter"));
        assert!(expanded.contains("# [scope] pub tenant_id : String"));

        // Shared parsql attributes
        assert!(expanded.contains("# [table (\"billing_orders\")]"));
        assert!(expanded.contains("# [scope (\"tenant_id\")]"));
        assert!(expanded.contains("# [where_clause (\"id = :id AND tenant_id = :tenant_id\")]"));

        // #[crud_ignore] field is excluded from parsql companion structs
        assert!(!expanded.contains("pub transient_cache"));
    }

    #[test]
    fn columns_storage_mode_defaults_table_and_parsql_path() {
        let input: DeriveInput = syn::parse_str(
            r#"
            #[clrinf_crud(storage = "columns", id = "order_id", tenant = "org_id")]
            pub struct Category {
                pub order_id: i64,
                pub org_id: String,
                pub name: String,
            }
            "#,
        )
        .unwrap();

        let expanded = expand(&input).unwrap().to_string();
        assert!(expanded.contains("pub const TABLE_NAME : & 'static str = \"categories\""));
        assert!(expanded.contains(":: parsql :: prelude :: Insertable"));
        assert!(expanded.contains(":: parsql :: prelude :: Filterable"));
        assert!(expanded.contains("# [table (\"categories\")]"));
        assert!(expanded.contains("# [scope (\"org_id\")]"));
        assert!(
            expanded.contains("# [where_clause (\"order_id = :order_id AND org_id = :org_id\")]")
        );
        assert!(expanded.contains("# [scope] pub org_id : String"));
        assert!(!expanded.contains("# [version]"));
    }

    #[test]
    fn invalid_storage_mode_produces_compile_error() {
        let input: DeriveInput = syn::parse_str(
            r#"
            #[clrinf_crud(storage = "bad")]
            pub struct Order {
                pub id: String,
                pub tenant_id: String,
            }
            "#,
        )
        .unwrap();

        let err = expand(&input).unwrap_err();
        let msg = err.to_string();
        assert!(
            msg.contains("unknown storage mode 'bad'"),
            "unexpected error: {msg}"
        );
    }
}

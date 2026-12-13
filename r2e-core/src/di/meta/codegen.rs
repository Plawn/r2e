//! Shared implementation of HTTP, SSE and WebSocket route metadata.
//! The macro calls the probes at the concrete type sites so method resolution
//! can select an inherent method or the fallback on a second reference.

use super::{
    __BodyProbeResult, ParamInfo, ParamLocation, RequestBody, RequestBodySchema,
    ResponseBodySchema, ResponseContent,
};
use crate::error::RejectionKind;
use crate::web::params::ParamsMetadata;
use crate::web::validation::Validate;
use serde_json::Value;
use std::marker::PhantomData;

pub struct Probe<T>(PhantomData<T>);

impl<T> Probe<T> {
    pub const VALUE: Self = Self(PhantomData);
}

impl<T: ResponseBodySchema> Probe<T> {
    pub fn __r2e_response(&self) -> Option<Vec<ResponseContent>> {
        Some(T::response_contents())
    }
}

impl<T: RequestBodySchema> Probe<T> {
    pub fn __r2e_body(&self) -> Option<__BodyProbeResult> {
        Some(__BodyProbeResult {
            content_type: T::content_type(),
            schema: T::body_schema(),
            rejection_kinds: T::rejection_kinds(),
        })
    }
}

impl<T: ParamsMetadata> Probe<T> {
    pub fn __r2e_is_params(&self) -> bool {
        true
    }
}

impl<T: Validate> Probe<T>
where
    T::Context: Default,
{
    pub fn __r2e_validates(&self) -> bool {
        true
    }
}

pub trait Fallback {
    fn __r2e_response(&self) -> Option<Vec<ResponseContent>> {
        None
    }

    fn __r2e_body(&self) -> Option<__BodyProbeResult> {
        None
    }

    fn __r2e_is_params(&self) -> bool {
        false
    }

    fn __r2e_validates(&self) -> bool {
        false
    }
}

impl<T> Fallback for &Probe<T> {}

pub fn route_path(prefix: Option<&str>, path: &str) -> String {
    match prefix {
        Some(prefix) => format!("{prefix}{path}"),
        None => path.to_owned(),
    }
}

pub fn route_params(
    path: &str,
    extractors: Vec<Vec<(&str, Option<Value>)>>,
    mut declared: Vec<ParamInfo>,
) -> Vec<ParamInfo> {
    // Preserve template order, including placeholders in the controller prefix.
    let mut names = Vec::new();
    let mut rest = path;
    while let Some((_, after)) = rest.split_once('{') {
        let Some((name, tail)) = after.split_once('}') else {
            break;
        };
        let name = name.trim_start_matches('*');
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
        rest = tail;
    }

    // Only an extractor matching the full arity can type the path positionally.
    // A named Params field takes precedence without shifting later positions.
    let mut types = extractors.into_iter().find(|e| e.len() == names.len());
    let mut params = Vec::with_capacity(names.len() + declared.len());
    for (i, name) in names.into_iter().enumerate() {
        if let Some(pos) = declared
            .iter()
            .position(|p| p.location == ParamLocation::Path && p.name == name)
        {
            params.push(declared.remove(pos));
        } else {
            let (ty, schema) = types
                .as_mut()
                .map_or(("string", None), |t| (t[i].0, t[i].1.take()));
            params.push(ParamInfo::new(name, ParamLocation::Path, ty, true).with_schema(schema));
        }
    }
    for param in declared {
        if !params
            .iter()
            .any(|p| p.name == param.name && p.location == param.location)
        {
            params.push(param);
        }
    }
    params
}

pub fn rejection_kinds(
    mut kinds: Vec<RejectionKind>,
    params: &[ParamInfo],
    has_identity: bool,
    validates: bool,
    body: Option<&__BodyProbeResult>,
) -> Vec<RejectionKind> {
    kinds.extend(params.iter().map(|p| match p.location {
        ParamLocation::Path => RejectionKind::InvalidPath,
        ParamLocation::Query => RejectionKind::InvalidQuery,
        ParamLocation::Header => RejectionKind::InvalidHeader,
    }));
    if has_identity {
        kinds.push(RejectionKind::Unauthenticated);
    }
    if validates {
        kinds.push(RejectionKind::Validation);
    }
    if let Some(body) = body {
        kinds.extend_from_slice(&body.rejection_kinds);
    }
    let mut seen = std::collections::HashSet::new();
    kinds.retain(|kind| seen.insert(*kind));
    kinds
}

pub fn request_body(body: Option<__BodyProbeResult>, required: bool) -> Option<RequestBody> {
    body.map(|body| RequestBody {
        content_type: body.content_type.to_owned(),
        schema: body.schema,
        required,
    })
}

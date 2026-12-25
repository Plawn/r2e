//! Shared parsing for transport method `#[inject(identity)]` parameters.

use crate::model::types::IdentityParam;
use crate::parsing::controller_parsing::has_identity_qualifier;
use crate::util::type_utils::unwrap_option_type;

/// Parse an `#[inject(identity)]` parameter marker and normalize its optional
/// type. Rejects the removed `#[identity]` spelling across all transports.
pub(crate) fn parse_identity_param(
    param: &syn::PatType,
    index: usize,
) -> syn::Result<Option<IdentityParam>> {
    if let Some(attr) = param.attrs.iter().find(|a| a.path().is_ident("identity")) {
        return Err(syn::Error::new_spanned(
            attr,
            "`#[identity]` was removed; use `#[inject(identity)]`",
        ));
    }

    let has_inject_identity = param
        .attrs
        .iter()
        .any(|a| a.path().is_ident("inject") && has_identity_qualifier(a));
    if !has_inject_identity {
        return Ok(None);
    }

    let declared_ty = (*param.ty).clone();
    let (ty, is_optional) = match unwrap_option_type(&declared_ty) {
        Some(inner) => (inner.clone(), true),
        None => (declared_ty, false),
    };

    Ok(Some(IdentityParam {
        index,
        ty,
        is_optional,
    }))
}

/// Strip `#[inject(identity)]` after duplicate checks, preserving its span.
pub(crate) fn strip_identity_param_attrs(param: &mut syn::PatType) {
    param
        .attrs
        .retain(|a| !(a.path().is_ident("inject") && has_identity_qualifier(a)));
}

//! The attributes of `laravel-tenantry` for tenant models: `#[tenant_model]` and `#[hooks]`.
//!
//! The crate reads and writes Rust syntax, and knows nothing of tenants or of the framework. So the
//! compiler keeps the rest of `laravel-tenantry` out of it. The code that the attributes write
//! names `laravel_tenantry` and `laravel`, and compiles in the application.

#![warn(
    missing_docs,
    unreachable_pub,
    clippy::allow_attributes,
    clippy::dbg_macro,
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::let_underscore_must_use,
    clippy::panic,
    clippy::print_stderr,
    clippy::print_stdout,
    clippy::todo,
    clippy::unimplemented,
    clippy::unwrap_used
)]

use proc_macro::TokenStream;
use proc_macro2::{Span, TokenStream as Tokens};
use quote::{quote, quote_spanned};
use syn::ext::IdentExt;
use syn::parse::{ParseStream, Parser};
use syn::punctuated::Punctuated;
use syn::{Attribute, Expr, Field, FnArg, GenericArgument, Ident, ImplItem, ImplItemFn, ItemImpl};
use syn::{ItemStruct, Meta, PathArguments, Token, Type, parenthesized, token};
use syn::{parse_quote, parse_quote_spanned};

const ABOVE_MODEL: &str = "`#[laravel_tenantry::tenant_model]` found no `#[model]` below it; put it \
                           above `#[model]` on the struct of a model";

const TAKES_COLUMN: &str = "`#[laravel_tenantry::tenant_model]` takes the tenant column, as in \
                            `column = team_id`";

const ON_HOOKS: &str = "`#[laravel_tenantry::hooks]` goes on the `impl Hooks` of a tenant model";

const CHECKED: [&str; 8] = [
    "has_one",
    "has_many",
    "belongs_to",
    "belongs_to_many",
    "morph_one",
    "morph_many",
    "morph_to_many",
    "morphed_by_many",
];

/// Makes a model a tenant model, whose rows belong to a tenant. It goes above `#[model]`, as in
/// `#[laravel_tenantry::tenant_model] #[model] pub struct Project`.
///
/// It implements `laravel_tenantry::TenantModel` for the model. The tenant column is `tenant_id`,
/// and `#[laravel_tenantry::tenant_model(column = team_id)]` names another field.
///
/// A model without `#[model(hooks)]` gets `hooks`, and an `impl Hooks` whose `creating` sets the
/// tenant column to the current tenant's ID. A model with `#[model(hooks)]` keeps its own
/// `impl Hooks`, and marks it with `#[laravel_tenantry::hooks]`.
///
/// A relationship of the model to a tenant model takes that model's condition as its filter, as
/// in `#[has_many(filter = Task::scope())]`. Without it, the model doesn't compile, and neither
/// does a filter of another type. The check covers `has_one`, `has_many`, `belongs_to`,
/// `belongs_to_many`, `morph_one`, `morph_many`, `morph_to_many`, and `morphed_by_many`.
#[proc_macro_attribute]
pub fn tenant_model(args: TokenStream, item: TokenStream) -> TokenStream {
    let expanded = tenant_model_of(args.into(), item.clone().into());
    or_the_item(expanded, item)
}

/// Marks the `impl Hooks` of a tenant model with `#[model(hooks)]`. Its `creating` hook then sets
/// the tenant column to the current tenant's ID first, and runs the application's code after.
/// An `impl Hooks` without `creating` gets one that sets the tenant column.
#[proc_macro_attribute]
pub fn hooks(args: TokenStream, item: TokenStream) -> TokenStream {
    let expanded = hooks_of(args.into(), item.clone().into());
    or_the_item(expanded, item)
}

fn or_the_item(expanded: syn::Result<Tokens>, item: TokenStream) -> TokenStream {
    match expanded {
        Ok(expanded) => expanded.into(),
        Err(error) => {
            let mut item = Tokens::from(item);
            item.extend(error.to_compile_error());
            item.into()
        }
    }
}

fn tenant_model_of(args: Tokens, item: Tokens) -> syn::Result<Tokens> {
    let column = column_of(args)?;
    let mut model: ItemStruct =
        syn::parse2(item).map_err(|_| syn::Error::new(Span::call_site(), ABOVE_MODEL))?;
    let attribute = model
        .attrs
        .iter_mut()
        .find(|attribute| is_last(attribute.path(), "model"))
        .ok_or_else(|| syn::Error::new(Span::call_site(), ABOVE_MODEL))?;
    let had_hooks = add_hooks(attribute)?;
    let name = &model.ident;
    let field = model
        .fields
        .iter()
        .find(|field| {
            field
                .ident
                .as_ref()
                .is_some_and(|ident| ident.unraw() == column.unraw())
        })
        .ok_or_else(|| {
            let message = format!(
                "`{name}` has no field `{column}` for the tenant column; add it, or name another \
                 field with `#[laravel_tenantry::tenant_model(column = ..)]`"
            );
            syn::Error::new(column.span(), message)
        })?;
    let (field, value) = (&field.ident, &field.ty);

    let hooks = (!had_hooks).then(|| {
        let creating = creating();
        quote! {
            impl ::laravel::model::Hooks for #name {
                #creating
            }

            impl ::laravel_tenantry::TenantHooks for #name {}
        }
    });

    let checks = checks(name, model.fields.iter().filter_map(relationship));

    Ok(quote! {
        #model

        #checks

        impl ::laravel_tenantry::TenantModel for #name {
            type Value = #value;

            const COLUMN: ::laravel::model::Column<Self, #value> = Self::#field;

            fn ours() -> ::laravel::db::Builder<Self> {
                Self::query().filter(<Self as ::laravel_tenantry::TenantModel>::scope())
            }
        }

        #hooks
    })
}

struct Relationship<'a> {
    field: &'a Ident,
    kind: String,
    related: &'a Type,
    filter: Option<Expr>,
}

fn relationship(field: &Field) -> Option<Relationship<'_>> {
    let (kind, attribute) = field.attrs.iter().find_map(|attribute| {
        let kind = attribute.path().get_ident()?.to_string();
        CHECKED
            .contains(&kind.as_str())
            .then_some((kind, attribute))
    })?;
    Some(Relationship {
        field: field.ident.as_ref()?,
        kind,
        related: related(&field.ty)?,
        filter: filter(attribute).ok()?,
    })
}

fn related(ty: &Type) -> Option<&Type> {
    let (_, related) = first_argument(ty)?;
    match first_argument(related) {
        Some((option, inner)) if option == "Option" => Some(inner),
        _ => Some(related),
    }
}

fn first_argument(ty: &Type) -> Option<(&Ident, &Type)> {
    let Type::Path(path) = ty else { return None };
    let last = path.path.segments.last()?;
    let PathArguments::AngleBracketed(arguments) = &last.arguments else {
        return None;
    };
    match arguments.args.first()? {
        GenericArgument::Type(argument) => Some((&last.ident, argument)),
        _ => None,
    }
}

fn filter(attribute: &Attribute) -> syn::Result<Option<Expr>> {
    let mut filter = None;
    if let Meta::Path(_) = attribute.meta {
        return Ok(filter);
    }
    attribute.parse_nested_meta(|meta| {
        if meta.path.is_ident("filter") {
            filter = Some(meta.value()?.parse()?);
        } else if meta.input.peek(Token![=]) {
            meta.value()?.parse::<Expr>()?;
        } else if meta.input.peek(token::Paren) {
            let arguments;
            parenthesized!(arguments in meta.input);
            arguments.parse::<Tokens>()?;
        }
        Ok(())
    })?;
    Ok(filter)
}

fn checks<'a>(model: &Ident, relationships: impl Iterator<Item = Relationship<'a>>) -> Tokens {
    let checks: Vec<_> = relationships
        .map(|relationship| check(model, relationship))
        .collect();
    if checks.is_empty() {
        return Tokens::new();
    }
    quote! {
        const _: () = {
            struct Related<R>(::core::marker::PhantomData<R>);
            #(#checks)*
        };
    }
}

fn check(model: &Ident, relationship: Relationship<'_>) -> Tokens {
    let Relationship {
        field,
        kind,
        related,
        filter,
    } = relationship;
    let field_name = field.unraw();
    let related_name = quote!(#related).to_string().replace(' ', "");
    let fix = format!("filter = {related_name}::scope()");
    let (message, label, unfiltered, filter) = match filter {
        None => (
            format!(
                "the relationship `{field_name}` of `{model}` has no filter, and `{related_name}` \
                 is a tenant model"
            ),
            format!("add `{fix}` to its `#[{kind}]`"),
            Some(quote!(
                struct Unfiltered;
            )),
            quote_spanned!(field.span()=> Unfiltered),
        ),
        Some(filter) => (
            format!(
                "the filter of the relationship `{field_name}` of `{model}` is a `{{Self}}`, not \
                 the condition of the tenant model `{related_name}`"
            ),
            format!("expected `{related_name}::scope()`"),
            None,
            quote!(#filter),
        ),
    };
    let note = format!(
        "a relationship to a tenant model reads only the current tenant's rows: write \
         `#[{kind}({fix})]`, and `{related_name}::scope() & ..` to add a condition"
    );
    quote! {
        const _: () = {
            #[diagnostic::on_unimplemented(message = #message, label = #label, note = #note)]
            trait Filter<R> {}

            impl<R> Filter<R> for ::laravel_tenantry::TenantScope<R> {}

            trait OfTenantModel<R> {
                fn check<F: Filter<R>>(&self, _: F) {}
            }

            impl<R: ::laravel_tenantry::TenantModel> OfTenantModel<R> for Related<R> {}

            trait OfOtherModel {
                fn check<F>(&self, _: F) {}
            }

            impl<R> OfOtherModel for &Related<R> {}

            #unfiltered

            let _ = || (&Related::<#related>(::core::marker::PhantomData)).check(#filter);
        };
    }
}

fn column_of(args: Tokens) -> syn::Result<Ident> {
    if args.is_empty() {
        return Ok(Ident::new("tenant_id", Span::call_site()));
    }
    let column = |input: ParseStream| {
        let option: Ident = input.parse()?;
        if option != "column" {
            return Err(input.error(TAKES_COLUMN));
        }
        input.parse::<Token![=]>()?;
        let column = input.parse()?;
        input.parse::<Option<Token![,]>>()?;
        Ok(column)
    };
    column
        .parse2(args)
        .map_err(|error| syn::Error::new(error.span(), TAKES_COLUMN))
}

fn is_last(path: &syn::Path, name: &str) -> bool {
    path.segments.last().is_some_and(|last| last.ident == name)
}

fn add_hooks(attribute: &mut Attribute) -> syn::Result<bool> {
    let mut options = match &attribute.meta {
        Meta::Path(_) => Punctuated::new(),
        _ => attribute.parse_args_with(Punctuated::<Meta, Token![,]>::parse_terminated)?,
    };
    let hooks = |option: &Meta| matches!(option, Meta::Path(path) if path.is_ident("hooks"));
    if options.iter().any(hooks) {
        return Ok(true);
    }
    options.push(parse_quote!(hooks));
    let path = attribute.path();
    *attribute = parse_quote!(#[#path(#options)]);
    Ok(false)
}

fn creating() -> ImplItemFn {
    parse_quote! {
        fn creating(
            draft: &mut ::laravel::model::Draft<Self>,
        ) -> impl ::core::future::Future<Output = ::laravel::Result<()>> + ::core::marker::Send {
            ::core::future::ready(<Self as ::laravel_tenantry::TenantModel>::set_tenant(draft))
        }
    }
}

fn hooks_of(args: Tokens, item: Tokens) -> syn::Result<Tokens> {
    if !args.is_empty() {
        return Err(syn::Error::new_spanned(
            args,
            "`#[laravel_tenantry::hooks]` takes no arguments",
        ));
    }
    let mut hooks: ItemImpl =
        syn::parse2(item).map_err(|_| syn::Error::new(Span::call_site(), ON_HOOKS))?;
    let of_hooks = hooks.trait_.as_ref();
    if !of_hooks.is_some_and(|(_, path, _)| is_last(path, "Hooks")) {
        return Err(syn::Error::new(Span::call_site(), ON_HOOKS));
    }
    let creating = hooks.items.iter_mut().find_map(|item| match item {
        ImplItem::Fn(function) if function.sig.ident == "creating" => Some(function),
        _ => None,
    });
    match creating {
        Some(creating) => set_the_tenant_first(creating)?,
        None => hooks.items.push(ImplItem::Fn(self::creating())),
    }

    let model = &hooks.self_ty;
    let (generics, _, bounds) = hooks.generics.split_for_impl();
    Ok(quote! {
        #hooks

        impl #generics ::laravel_tenantry::TenantHooks for #model #bounds {}
    })
}

fn set_the_tenant_first(creating: &mut ImplItemFn) -> syn::Result<()> {
    let mut inputs = creating.sig.inputs.iter_mut();
    let (Some(FnArg::Typed(input)), None) = (inputs.next(), inputs.next()) else {
        return Err(syn::Error::new_spanned(
            &creating.sig,
            "`creating` takes one argument, the draft",
        ));
    };
    let draft = Ident::new("draft", Span::mixed_site());
    let pattern = std::mem::replace(&mut *input.pat, parse_quote!(#draft));
    let set = quote!(<Self as ::laravel_tenantry::TenantModel>::set_tenant(&mut *#draft));
    let body = &mut creating.block;
    let span = body.brace_token.span.join();

    body.stmts = if creating.sig.asyncness.is_some() {
        let stmts = &body.stmts;
        parse_quote_spanned! {span=>
            #set?;
            let #pattern = #draft;
            #(#stmts)*
        }
    } else {
        let (set_the_tenant, hook) = (
            Ident::new("set_the_tenant", Span::mixed_site()),
            Ident::new("hook", Span::mixed_site()),
        );
        let stmts = &body.stmts;
        parse_quote_spanned! {span=>
            let #set_the_tenant = #set;
            let #pattern = #draft;
            let #hook = { #(#stmts)* };
            async move {
                match #set_the_tenant {
                    ::core::result::Result::Ok(()) => #hook.await,
                    ::core::result::Result::Err(error) => ::core::result::Result::Err(error),
                }
            }
        }
    };
    Ok(())
}

#[cfg(test)]
mod tests {
    use quote::quote;

    use super::{hooks_of, tenant_model_of};

    fn error(expanded: syn::Result<proc_macro2::TokenStream>) -> String {
        expanded.unwrap_err().to_string()
    }

    fn text(expanded: syn::Result<proc_macro2::TokenStream>) -> String {
        expanded.unwrap().to_string()
    }

    #[test]
    fn a_tenant_model_below_model_names_the_order() {
        let below = tenant_model_of(
            quote!(),
            quote!(
                pub struct Project {
                    pub tenant_id: i64,
                }
            ),
        );
        let not_a_struct = tenant_model_of(quote!(), quote!(impl Project {}));

        assert!(error(below).contains("put it above `#[model]`"));
        assert!(error(not_a_struct).contains("put it above `#[model]`"));
    }

    #[test]
    fn a_tenant_model_without_its_column_names_it() {
        let model = quote!(
            #[model]
            pub struct Project {
                pub team: i64,
            }
        );

        assert!(error(tenant_model_of(quote!(), model.clone())).contains("no field `tenant_id`"));
        let column = tenant_model_of(quote!(column = team_id), model.clone());
        assert!(error(column).contains("no field `team_id`"));
        for wrong in [
            quote!(table = team),
            quote!(column team),
            quote!(column = team, x),
        ] {
            let wrong = tenant_model_of(wrong, model.clone());
            assert!(error(wrong).contains("takes the tenant column"));
        }
        assert!(text(tenant_model_of(quote!(column = team,), model)).contains("Self :: team"));
    }

    #[test]
    fn a_tenant_model_adds_hooks_once() {
        let expand = |model| text(tenant_model_of(quote!(), model));

        let plain = expand(quote!(
            #[model]
            pub struct Project {
                pub tenant_id: i64,
            }
        ));
        assert!(plain.contains("# [model (hooks)]"));
        assert!(plain.contains("impl :: laravel :: model :: Hooks for Project"));
        let named = expand(quote!(
            #[laravel::model::model(table = "work")]
            struct Project {
                tenant_id: i64,
            }
        ));
        assert!(named.contains("# [laravel :: model :: model (table = \"work\" , hooks)]"));
        let own = expand(quote!(
            #[model(hooks)]
            pub struct Project {
                pub tenant_id: i64,
            }
        ));
        assert!(own.contains("# [model (hooks)]"));
        assert!(!own.contains("Hooks for Project"));
        assert!(!own.contains("TenantHooks"));
        let wrong = tenant_model_of(
            quote!(),
            quote!(
                #[model = 1]
                struct Project {
                    tenant_id: i64,
                }
            ),
        );
        assert!(wrong.is_err());
    }

    fn checks_of(fields: &proc_macro2::TokenStream) -> String {
        text(tenant_model_of(
            quote!(),
            quote!(
                #[model]
                pub struct Project {
                    pub tenant_id: i64,
                    #fields
                }
            ),
        ))
    }

    #[test]
    fn a_relationship_without_a_filter_names_the_filter() {
        let checks = checks_of(&quote!(
            #[has_many]
            pub tasks: HasMany<Task>,
        ));

        assert!(checks.contains(
            "\"the relationship `tasks` of `Project` has no filter, and `Task` is a tenant model\""
        ));
        assert!(checks.contains("\"add `filter = Task::scope()` to its `#[has_many]`\""));
        assert!(checks.contains("`#[has_many(filter = Task::scope())]`"));
        assert!(checks.contains("struct Unfiltered ;"));
        assert!(checks.contains(
            "Related :: < Task > (:: core :: marker :: PhantomData)) . check (Unfiltered)"
        ));
    }

    #[test]
    fn a_relationship_with_a_filter_checks_its_type() {
        let checks = checks_of(&quote!(
            #[has_one(foreign_key = "project_id", latest_of_many, of_many(Task::id, max), filter = Task::scope() & Task::done)]
            pub task: HasOne<Option<crate::work::Task>>,
        ));

        assert!(checks.contains(
            "\"the filter of the relationship `task` of `Project` is a `{Self}`, not the condition \
             of the tenant model `crate::work::Task`\""
        ));
        assert!(checks.contains("`#[has_one(filter = crate::work::Task::scope())]`"));
        assert!(checks.contains("check (Task :: scope () & Task :: done)"));
        assert!(checks.contains("Related :: < crate :: work :: Task >"));
        assert!(!checks.contains("Unfiltered"));
    }

    #[test]
    fn each_relationship_with_a_related_model_is_checked() {
        for kind in super::CHECKED {
            let kind = syn::Ident::new(kind, proc_macro2::Span::call_site());
            let checks = checks_of(&quote!(
                #[serde(skip)]
                #[#kind(Comment::commentable)]
                pub related: Relation<Task>,
            ));
            assert!(checks.contains("Related :: < Task >"), "{kind}");
        }
        let boxed = checks_of(&quote!(
            #[has_many]
            pub tasks: HasMany<Box<Task>>,
        ));
        assert!(boxed.contains("Related :: < Box < Task > >"));
    }

    #[test]
    fn other_fields_and_relationships_are_left_to_the_guard() {
        let checks = checks_of(&quote!(
            pub name: String,
            pub tags: Vec<String>,
            #[morph_to]
            pub commentable: MorphTo<Commentable>,
            #[has_many_through(Project::environments, Environment::deployments)]
            pub deployments: HasManyThrough<Deployment>,
            #[has_many = 1]
            pub broken: HasMany<Task>,
            #[has_many(filter)]
            pub empty: HasMany<Task>,
            #[has_many]
            pub array: [Task; 1],
            #[has_many]
            pub lifetime: HasMany<'static>,
            #[has_many]
            pub bare: HasMany,
            #[laravel::model::has_many]
            pub path: HasMany<Task>,
        ));

        assert!(!checks.contains("Related"));
        assert!(!checks.contains("const _"));
    }

    #[test]
    fn hooks_goes_on_an_impl_of_hooks() {
        let on_a_struct = hooks_of(
            quote!(),
            quote!(
                struct Project;
            ),
        );
        let on_another_trait = hooks_of(quote!(), quote!(impl Clone for Project {}));
        let inherent = hooks_of(quote!(), quote!(impl Project {}));
        let with_arguments = hooks_of(quote!(column), quote!(impl Hooks for Project {}));

        assert!(error(on_a_struct).contains("goes on the `impl Hooks`"));
        assert!(error(on_another_trait).contains("goes on the `impl Hooks`"));
        assert!(error(inherent).contains("goes on the `impl Hooks`"));
        assert!(error(with_arguments).contains("takes no arguments"));
    }

    #[test]
    fn hooks_without_creating_keeps_the_other_hooks() {
        let deleting = hooks_of(
            quote!(),
            quote!(impl Hooks for Project {
                async fn deleting(&self) -> laravel::Result<()> { Ok(()) }
            }),
        );

        let deleting = text(deleting);
        assert!(deleting.contains("async fn deleting (& self)"));
        assert!(deleting.contains("fn creating"));
    }

    #[test]
    fn hooks_needs_the_draft() {
        let two = hooks_of(
            quote!(),
            quote!(impl Hooks for Project {
                async fn creating(a: &mut Draft<Self>, b: i64) -> laravel::Result<()> { Ok(()) }
            }),
        );
        let none = hooks_of(
            quote!(),
            quote!(impl Hooks for Project {
                async fn creating() -> laravel::Result<()> { Ok(()) }
            }),
        );

        assert!(error(two).contains("takes one argument"));
        assert!(error(none).contains("takes one argument"));
    }
}

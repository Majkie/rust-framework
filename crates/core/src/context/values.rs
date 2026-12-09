use std::sync::{Arc, Mutex, PoisonError};

use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::Context;
use crate::context::Internals;

/// A context's values, both those its log lines carry and hidden ones.
#[derive(Debug, Clone, Default)]
pub struct Values {
    pub logged: Map<String, Value>,
    pub(super) hidden: Map<String, Value>,
}

/// Adds a value to the current context, such as the user or tenant that a request is for.
///
/// Every log line written in the context from then on carries the value, including the report of
/// an error that fails the request. Adding a key again replaces its value.
///
/// ```no_run
/// use laravel::http::{Middleware, Next, Request, Response};
///
/// # fn tenant_of(request: &Request) -> &'static str { "acme" }
/// struct IdentifyTenant;
///
/// impl Middleware for IdentifyTenant {
///     async fn handle(&self, request: Request, next: Next) -> laravel::Result<Response> {
///         laravel::context::add("tenant", tenant_of(&request));
///
///         Ok(next.run(request).await)
///     }
/// }
/// ```
///
/// If the value can't be serialized as JSON, `add` logs an error and leaves
/// the context unchanged.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn add(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::add()").add_value(key, value, false);
}

/// Adds a value to the current context that log lines don't carry, such as a token that only
/// your own code reads.
///
/// Read the value with [`get_hidden`].
///
/// If the value can't be serialized as JSON, `add_hidden` logs an error and
/// leaves the context unchanged.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn add_hidden(key: &str, value: impl Serialize) {
    Context::expect("laravel::context::add_hidden()").add_value(key, value, true);
}

/// Returns the value added to the current context with [`add`], or `None` if
/// the key has no value or the value doesn't deserialize as a `T`.
///
/// ```no_run
/// # fn example() {
/// let tenant: Option<String> = laravel::context::get("tenant");
/// # }
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn get<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::get()").value(key, false)
}

/// Returns the value added to the current context with [`add_hidden`], or
/// `None` if the key has no hidden value or the value doesn't deserialize as
/// a `T`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn get_hidden<T: DeserializeOwned>(key: &str) -> Option<T> {
    Context::expect("laravel::context::get_hidden()").value(key, true)
}

/// Returns whether the current context has a value for `key`, added with
/// [`add`]. Hidden values don't count.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn has(key: &str) -> bool {
    Context::expect("laravel::context::has()")
        .values()
        .logged
        .contains_key(key)
}

/// Removes the value added with [`add`] for `key`, so later log lines don't
/// carry it.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn forget(key: &str) {
    Context::expect("laravel::context::forget()").change_values(|values| values.logged.remove(key));
}

/// Removes the value added with [`add_hidden`] for `key`.
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn forget_hidden(key: &str) {
    Context::expect("laravel::context::forget_hidden()").change_values(|values| values.hidden.remove(key));
}

/// Returns every value added to the current context with [`add`], without
/// the hidden ones.
///
/// A `tracing` layer also receives events written outside the application, such as at startup,
/// so check for a context before calling `all`:
///
/// ```
/// use laravel::context::{self, Context};
///
/// let values = Context::current().map(|_| context::all()).unwrap_or_default();
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
#[must_use]
pub fn all() -> Map<String, Value> {
    Context::expect("laravel::context::all()").values().logged.clone()
}

/// Runs `future` with its own copy of the current context's values, so the values it adds,
/// replaces, or forgets last only until it finishes.
///
/// The code that runs next to the future, and after it, sees the context's values as they were.
/// Inside the future, log lines carry its values, and a queued job dispatched there starts with
/// them, as does a task spawned with [`laravel::task::spawn`](crate::task::spawn).
///
/// ```no_run
/// use laravel::context;
///
/// # async fn send_invoices(tenant: &str) {}
/// # async fn example() {
/// context::add("tenant", "acme");
///
/// context::scope(async {
///     context::add("tenant", "globex");
///
///     send_invoices("globex").await;
/// })
/// .await;
///
/// assert_eq!(context::get::<String>("tenant").as_deref(), Some("acme"));
/// # }
/// ```
///
/// # Panics
///
/// Panics outside the application.
#[track_caller]
pub fn scope<F: Future>(future: F) -> impl Future<Output = F::Output> {
    Context::expect("laravel::context::scope()")
        .with_own_values()
        .scope(future)
}

impl Values {
    pub const fn hidden(&self) -> &Map<String, Value> {
        &self.hidden
    }
}

impl Context {
    fn add_value(&self, key: &str, value: impl Serialize, hidden: bool) {
        // Serialize before locking because serialization may log and read these values...
        let value = match serde_json::to_value(value) {
            Ok(value) => value,
            Err(error) => {
                crate::foundation::telemetry::logging(
                    &error,
                    || tracing::error!(key, %error, "the context value can't be serialized as JSON, so it wasn't added"),
                );
                return;
            }
        };

        self.change_values(|values| {
            let values = if hidden { &mut values.hidden } else { &mut values.logged };

            values.insert(key.to_owned(), value);
        });
    }

    fn value<T: DeserializeOwned>(&self, key: &str, hidden: bool) -> Option<T> {
        // Deserialize from a snapshot outside the lock so deserialization can reenter...
        let snapshot = self.values();
        let values = if hidden { &snapshot.hidden } else { &snapshot.logged };

        T::deserialize(values.get(key)?).ok()
    }

    pub(super) fn change_values<R>(&self, change: impl FnOnce(&mut Values) -> R) -> R {
        let values = self
            .scoped_values
            .as_deref()
            .unwrap_or_else(|| &self.state.cold().values);
        let mut values = values.lock().unwrap_or_else(PoisonError::into_inner);

        change(Arc::make_mut(&mut values))
    }

    /// This context with a copy of its values, which changes made through it leave the original's alone.
    fn with_own_values(mut self) -> Self {
        self.scoped_values = Some(Arc::new(Mutex::new(self.values())));
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::App;

    fn context() -> Context {
        Context::new(App::empty(), None)
    }

    #[test]
    fn values_are_added_read_and_forgotten() {
        context().sync_scope(|| {
            add("user_id", 42);
            add_hidden("token", "secret");

            assert_eq!(get::<u64>("user_id"), Some(42));
            assert_eq!(get::<String>("user_id"), None, "not a `String`");
            assert_eq!(get::<String>("token"), None, "hidden");
            assert_eq!(get_hidden::<String>("token").as_deref(), Some("secret"));
            assert!(has("user_id"));
            assert_eq!(
                all(),
                serde_json::json!({ "user_id": 42 }).as_object().cloned().unwrap()
            );

            forget("user_id");
            forget_hidden("token");
            assert!(!has("user_id"));
            assert_eq!(get_hidden::<String>("token"), None);
        });
    }

    #[tokio::test]
    async fn a_scopes_changes_end_with_it() {
        context()
            .scope(async {
                add("tenant", "acme");
                add("user_id", 42);

                scope(async {
                    add("tenant", "globex");
                    add_hidden("token", "secret");
                    forget("user_id");

                    assert_eq!(get::<String>("tenant").as_deref(), Some("globex"));
                    assert_eq!(get_hidden::<String>("token").as_deref(), Some("secret"));
                    assert!(!has("user_id"));
                })
                .await;

                assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));
                assert_eq!(get_hidden::<String>("token"), None);
                assert!(has("user_id"));
            })
            .await;
    }

    #[tokio::test]
    async fn code_that_runs_beside_a_scope_keeps_the_contexts_values() {
        context()
            .scope(async {
                add("tenant", "acme");

                let scoped = scope(async {
                    add("tenant", "globex");
                    tokio::task::yield_now().await;

                    get::<String>("tenant")
                });
                let beside = async { get::<String>("tenant") };

                let (scoped, beside) = tokio::join!(scoped, beside);
                assert_eq!(scoped.as_deref(), Some("globex"));
                assert_eq!(beside.as_deref(), Some("acme"));
            })
            .await;
    }

    #[tokio::test]
    async fn a_scope_inside_a_scope_starts_with_the_outer_scopes_values() {
        context()
            .scope(async {
                scope(async {
                    add("tenant", "acme");

                    scope(async {
                        assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));
                        add("tenant", "globex");
                    })
                    .await;

                    assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));
                })
                .await;

                assert!(!has("tenant"));
            })
            .await;
    }

    #[test]
    fn a_value_can_add_values_while_its_serialized() {
        struct Tenant;

        impl Serialize for Tenant {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                add("serialized", true);
                serializer.serialize_str("acme")
            }
        }

        context().sync_scope(|| {
            add("tenant", Tenant);

            assert_eq!(get::<String>("tenant").as_deref(), Some("acme"));
            assert!(has("serialized"));
        });
    }
}

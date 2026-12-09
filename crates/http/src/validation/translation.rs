use std::fmt;

use laravel_core::context::{Context, Internals};

type Translator = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

/// How the application validates, configured with
/// [`ApplicationBuilder::with_validation`](crate::foundation::ApplicationBuilder::with_validation)
/// and a package's [`Registrar::validation`](crate::container::Registrar::validation).
#[derive(Default)]
pub struct ValidationConfig {
    translator: Option<Translator>,
}

impl ValidationConfig {
    /// Sets the function that words the built-in rules' messages and the fields' names in another
    /// language. A later call replaces the function, so the application's wins over a package's.
    ///
    /// The validator calls the function with a key each time it writes a message, and uses the
    /// English wording when the function returns `None`. The keys are the ones Laravel reads from
    /// its `validation` language file:
    ///
    /// | Key | Words |
    /// | --- | --- |
    /// | `validation.required` | The message of the `required` rule, and so on for each rule |
    /// | `validation.custom.email.required` | The message of the `required` rule for the `email` field |
    /// | `validation.attributes.email` | The name of the `email` field, which fills in `:attribute` |
    ///
    /// A field inside a list is keyed with `*` in place of its index, such as
    /// `validation.attributes.members.*.name`. The returned message may use the rule's
    /// [placeholders](https://github.com/laravel/rust-framework/blob/0.x/docs/validation.md#custom-messages-and-labels).
    /// A message or label set on the field itself is used as written.
    ///
    /// ```
    /// use laravel::Application;
    ///
    /// Application::configure().with_validation(|validation, _| {
    ///     validation.translate(|key| match key {
    ///         "validation.required" => Some("Le champ :attribute est obligatoire.".to_owned()),
    ///         "validation.attributes.email" => Some("adresse e-mail".to_owned()),
    ///         _ => None,
    ///     });
    /// });
    /// ```
    pub fn translate(&mut self, translator: impl Fn(&str) -> Option<String> + Send + Sync + 'static) -> &mut Self {
        self.translator = Some(Box::new(translator));
        self
    }
}

impl fmt::Debug for ValidationConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ValidationConfig")
            .field("translates", &self.translator.is_some())
            .finish()
    }
}

/// The translated message of `rule` for the field at `path`: the field's own, or else the rule's.
pub(super) fn rule(path: &str, rule: &str) -> Option<String> {
    translated(|translate| {
        translate(&format!("validation.custom.{}.{rule}", key(path)))
            .or_else(|| translate(&format!("validation.{rule}")))
    })
}

/// The translated name of the field at `path`.
pub(super) fn attribute(path: &str) -> Option<String> {
    translated(|translate| translate(&format!("validation.attributes.{}", key(path))))
}

fn translated(lookup: impl FnOnce(&Translator) -> Option<String>) -> Option<String> {
    Context::with_current(|context| context.part::<ValidationConfig>().translator.as_ref().and_then(lookup)).flatten()
}

/// The path with `*` in place of each list index, so every item of a list shares its keys.
fn key(path: &str) -> String {
    path.split('.')
        .map(|segment| if segment.parse::<usize>().is_ok() { "*" } else { segment })
        .collect::<Vec<_>>()
        .join(".")
}

#[cfg(test)]
mod tests {
    #[test]
    fn list_indexes_become_wildcards() {
        assert_eq!(super::key("email"), "email");
        assert_eq!(super::key("members.0.emails.12"), "members.*.emails.*");
    }
}

use sqlx_core::{database::Database, type_checking::TypeChecking};

pub(crate) struct Any<DB: Database + TypeChecking>(DB);

impl<DB> super::DatabaseExt for Any<DB>
where
    DB: Database + TypeChecking + super::DatabaseExt<Database = DB>,
{
    type Database = DB;

    fn db_path() -> syn::Path {
        syn::parse_quote!(sqlx::any::Any)
    }

    fn describe_blocking(
        query: &str,
        database_url: &str,
        driver_config: &sqlx_core::config::drivers::Config,
    ) -> sqlx_core::Result<sqlx_core::describe::Describe<Self::Database>> {
        let database_url = database_url.strip_prefix("any+").unwrap_or(database_url);
        Self::Database::describe_blocking(query, database_url, driver_config)
    }

    fn matches(scheme: &str) -> bool {
        scheme
            .strip_prefix("any+")
            .is_some_and(|scheme| <Self::Database as Database>::URL_SCHEMES.contains(&scheme))
    }

    fn name() -> &'static str {
        static NAME: std::sync::OnceLock<String> = std::sync::OnceLock::new();
        NAME.get_or_init(|| format!("Any+{}", DB::NAME)).as_str()
    }

    fn row_path() -> syn::Path {
        syn::parse_quote!(sqlx::any::AnyRow)
    }

    async fn prepare_describe_connection(
        conn: &mut <Self::Database as Database>::Connection,
    ) -> sqlx_core::Result<()> {
        Self::Database::prepare_describe_connection(conn).await
    }
}

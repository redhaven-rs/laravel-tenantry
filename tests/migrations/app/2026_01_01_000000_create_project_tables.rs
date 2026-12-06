use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("users", |table| {
            table.id();
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("projects", |table| {
            table.id();
            table.big_integer("tenant_id");
            table.big_integer("user_id");
            table.string("name");
        })
        .await?;
    tx.schema()
        .create("documents", |table| {
            table.string("uuid").primary();
            table.big_integer("team_id");
            table.string("title");
        })
        .await
}

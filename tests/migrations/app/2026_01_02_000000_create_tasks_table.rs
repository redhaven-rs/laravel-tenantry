use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tasks", |table| {
            table.id();
            table.big_integer("tenant_id");
            table.big_integer("project_id");
            table.string("name");
        })
        .await
}

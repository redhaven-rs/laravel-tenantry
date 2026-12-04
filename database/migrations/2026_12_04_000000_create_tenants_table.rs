use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.string("id").primary();
            table.json("data");
            table.timestamp("created_at").use_current();
        })
        .await?;

    tx.schema()
        .create("domains", |table| {
            table.id();
            table.string("domain").unique();
            table.string("tenant_id").index();
            table.timestamp("created_at").use_current();

            table
                .foreign(["tenant_id"])
                .references("tenants", ["id"])
                .cascade_on_delete();
        })
        .await
}

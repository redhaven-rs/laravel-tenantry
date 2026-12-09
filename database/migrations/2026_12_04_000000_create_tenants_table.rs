use laravel::db::AnyTransaction;

pub(crate) async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("tenants", |table| {
            table.string("id").primary();
            table.json("data");
            table.boolean("down").default(false);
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
        .await?;

    tx.schema()
        .create("tenant_impersonations", |table| {
            table.string("token").primary();
            table.string("tenant_id").index();
            table.string("user_id");
            table.text("redirect");
            table.timestamp("expires_at");

            table
                .foreign(["tenant_id"])
                .references("tenants", ["id"])
                .cascade_on_delete();
        })
        .await
}

use laravel::db::AnyTransaction;

pub async fn migrate(_tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    let tenant: String = laravel_tenantry::id()?;

    laravel_tenantry::migrate(tenant).await.map(drop)
}

#[rocket::main]
async fn main() -> Result<(), rocket::Error> {
    ferric::run().await
}

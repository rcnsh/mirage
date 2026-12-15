fn main() {
    mirage_app::app::build(mirage_app::api::Client::from_env()).run();
}

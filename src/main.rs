use crate::{client::KsefClient, config::Config};

mod config;
// mod gui;
mod client;

#[tokio::main]
async fn main() {
    let config = Config::new(None).unwrap();

    let client = KsefClient::new(
        reqwest::Client::new(),
        config.nip.clone(),
        config.crt_path.clone(),
        config.key_path.clone(),
        config.key_password.clone(),
    );

    client.authenticate().await.unwrap();
}

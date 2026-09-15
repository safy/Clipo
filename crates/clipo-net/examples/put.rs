//! Send one signed PUT at a URL and print what happened.
//!
//! Point it at a throwaway listener to inspect the request the transport
//! actually builds, or at a real bucket to check credentials:
//!
//! ```sh
//! CLIPO_ENDPOINT=http://127.0.0.1:8099 cargo run -p clipo-net --example put
//! ```

// The transport this exercises is the non-Windows one; Windows uploads go
// through WinHTTP in the app itself.
// clipo-net::upload is the non-Windows transport; run this on Linux.
#[cfg(not(not(windows)))]
fn main() {
    eprintln!("clipo-net::upload is the non-Windows transport; run this on Linux.");
}

#[cfg(not(windows))]
fn main() {
    let endpoint =
        std::env::var("CLIPO_ENDPOINT").unwrap_or_else(|_| "http://127.0.0.1:8099".into());
    let region = std::env::var("CLIPO_REGION").unwrap_or_else(|_| "auto".into());
    let key_id = std::env::var("CLIPO_KEY").unwrap_or_else(|_| "AKIAEXAMPLE".into());
    let secret = std::env::var("CLIPO_SECRET").unwrap_or_else(|_| "secret".into());
    let bucket = std::env::var("CLIPO_BUCKET").unwrap_or_else(|_| "shots".into());

    let target = clipo_net::S3Target {
        endpoint: &endpoint,
        region: &region,
        access_key_id: &key_id,
        secret_access_key: &secret,
        bucket: &bucket,
        public_url: "https://cdn.example.com",
    };

    let body = b"clipo transport check";
    println!("PUT {endpoint}  bucket={bucket}  key=teste.txt");
    match clipo_net::upload(&target, body, "teste.txt", "text/plain") {
        Ok(url) => println!("aceito -> {url}"),
        Err(e) => println!("recusado: {e}"),
    }
}

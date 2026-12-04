//! 動作確認用の相手端末。画面なしで動く。
//!
//! 近くに端末が見つかったら、引数のファイルを送る。届いた申し込みはすべて受け取る。
//!
//! 共有コードを渡すと、近くの端末ではなくそのコードの相手へ送る。
//!
//!     cargo run -p nifuda-core --example peer -- <保存先フォルダ> [送るファイル] [相手の共有コード]

use nifuda_core::{Config, Engine, Event, Target};

#[tokio::main(flavor = "multi_thread")]
async fn main() -> anyhow::Result<()> {
    let mut args = std::env::args().skip(1);
    let dir = std::path::PathBuf::from(args.next().expect("保存先フォルダを指定してください"));
    let file = args.next().map(std::path::PathBuf::from);
    let code = args.next();
    std::fs::create_dir_all(&dir)?;

    let (engine, mut events) = Engine::start(Config {
        device_name: "テスト端末".into(),
        key_path: dir.join("peer.key"),
        download_dir: dir.join("received"),
    })
    .await?;

    let mut sent = false;
    while let Some(event) = events.recv().await {
        println!("{}", serde_json::to_string(&event)?);
        match event {
            Event::Nearby { devices } if !sent && code.is_none() => {
                if let (Some(device), Some(file)) = (devices.first(), file.clone()) {
                    sent = true;
                    engine.send(Target::Nearby(device.id.clone()), vec![file]);
                }
            }
            Event::Code { code: Some(_) } if !sent => {
                if let (Some(to), Some(file)) = (code.clone(), file.clone()) {
                    sent = true;
                    engine.send(Target::Code(to), vec![file]);
                }
            }
            Event::Incoming { id, .. } => engine.respond(id, true),
            _ => {}
        }
    }
    Ok(())
}

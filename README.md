# VRC Tool Switcher

A lightweight launcher for VRChat-related tools with OSC routing and automatic start/stop on HMD connection and SteamVR events.

VRChat 関連ツールのランチャー。OSC ルーティングと、HMD 接続時・SteamVR 起動時の自動起動／終了を備える。超軽量を第一に設計する。

## 状態

開発中。フェーズ 1（ランチャーの核＋OSC ルーティング＋起動引数）の叩き台。
仕様は [SPEC.md](SPEC.md) を参照。

## ビルド

```
cargo build --release
```

単一の exe ができる。設定は exe と同じフォルダの config.json に保存される。

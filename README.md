# Shadowmoon Drop

> 拖拽即发送，局域网直传

两台电脑之间传文件，不该先找 U 盘、也不用上传到网盘再下来。

属于 **Shadowmoon** 桌面应用家族。每个应用都能单独使用，接入协作总线后可与其它应用联动 ——
散是满天星，聚是一个整体。

## 功能

- 拖进来就发，无需配置
- 局域网自动发现对端设备
- 传输进度实时可见
- 收到文件后总线上广播，其它应用可以接着处理

## 技术栈

- **外壳**：Tauri 2（Windows 原生窗口 + WebView2）
- **前端**：React 19 + TypeScript + Vite
- **后端**：Rust

依赖 `packages/bus` 做设备发现与信令，实际传输走局域网直连。

## 开发

```bash
npm install

npm run dev        # 前端开发服务器，默认 http://localhost:1424
npm run tauri dev  # 启动桌面外壳（会自己拉起上面的 dev server）
```

后端测试：

```bash
cd src-tauri
cargo test
```

## 打包

```bash
npm run tauri build
```

产物在 `src-tauri/target/release/bundle/` 下（NSIS 安装包）。

## 许可

[MIT](LICENSE)

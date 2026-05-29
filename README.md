# 实时视频流系统 (WebAssembly + Go + Three.js)

一个完整的实时视频流系统，包含：
- **前端发送端**: 使用 WebAssembly (Rust) 对摄像头视频进行 H.264 软编码，通过 WebSocket 发送
- **流媒体服务器**: Go 语言编写，接收视频流并直接转发（不转码）
- **前端接收端**: 使用 Three.js 将视频纹理贴在旋转的 3D 立方体上展示

## 系统架构

```
┌─────────────────────┐      WebSocket       ┌─────────────────────┐      WebSocket       ┌─────────────────────┐
│  浏览器 (发送端)    │ ───────────────────> │   Go 流媒体服务器   │ ───────────────────> │  浏览器 (接收端)    │
│                     │                      │                     │                      │                     │
│  - getUserMedia     │   H.264 NAL 单元     │  - WebSocket 转发   │   H.264 NAL 单元     │  - Three.js 渲染    │
│  - Canvas 采集      │                      │  - 静态文件服务     │                      │  - 3D 立方体纹理    │
│  - Rust/WASM 编码   │                      │                     │                      │  - Web Worker 解码  │
└─────────────────────┘                      └─────────────────────┘                      └─────────────────────┘
```

## 目录结构

```
t38/
├── rust-wasm-encoder/    # Rust WebAssembly H.264 编码器
│   ├── Cargo.toml
│   └── src/
│       └── lib.rs
├── go-server/            # Go 流媒体服务器
│   ├── go.mod
│   └── main.go
├── frontend/             # 前端页面
│   ├── sender.html       # 视频发送端
│   ├── receiver.html     # 视频接收端 (Three.js)
│   ├── decoder-worker.js # H.264 解码 Web Worker
│   └── pkg/              # 编译后的 WASM 模块 (构建后生成)
├── build.ps1             # Windows 构建脚本
└── README.md
```

## 技术栈

### 发送端
- **Rust + WebAssembly**: 实现纯软件 H.264 编码器
  - RGBA 到 YUV420 色彩空间转换
  - 帧内预测 (DC 模式)
  - Hadamard 变换
  - 量化
  - 指数哥伦布熵编码
  - 标准 H.264 比特流格式 (Annex B)

### 服务器
- **Go**: 使用 gorilla/websocket 库
  - WebSocket 连接管理
  - 实时流转发 (无转码)
  - 静态文件服务

### 接收端
- **Three.js**: 3D 渲染
  - 旋转立方体
  - 视频纹理映射
  - OrbitControls 交互
- **Web Worker**: 视频解码
  - NAL 单元解析
  - 帧数据可视化

## 构建步骤

### 前置要求
1. **Rust** (https://rustup.rs/)
2. **Go** (https://golang.org/dl/)
3. **wasm-pack** (自动安装或 `cargo install wasm-pack`)

### 构建

在 Windows PowerShell 中执行：

```powershell
.\build.ps1
```

或手动构建：

1. 编译 Rust 为 WebAssembly:
```powershell
cd rust-wasm-encoder
wasm-pack build --target web --out-dir ../frontend/pkg
cd ..
```

2. 编译 Go 服务器:
```powershell
cd go-server
go mod tidy
go build -o ../stream-server.exe
cd ..
```

## 运行步骤

1. **启动服务器**:
```powershell
.\stream-server.exe
```

服务器将在 `:8080` 端口启动。

2. **打开发送端**:
在浏览器中访问: `http://localhost:8080/sender.html`
- 点击 "开始摄像头" 授权摄像头访问
- 点击 "连接服务器" 建立 WebSocket 连接
- 视频将自动编码并发送

3. **打开接收端**:
在另一个浏览器标签或设备中访问: `http://localhost:8080/receiver.html`
- 点击 "连接服务器" 接收视频流
- 视频将显示在旋转的 3D 立方体表面
- 使用鼠标可以控制视角（拖拽旋转、滚轮缩放、右键平移）

## 功能特性

### 发送端
- ✅ 摄像头实时采集
- ✅ WASM H.264 软编码
- ✅ WebSocket 二进制传输
- ✅ 实时帧率和码率统计
- ✅ 可配置分辨率和帧率

### 接收端
- ✅ Three.js 3D 场景
- ✅ 视频纹理实时更新
- ✅ 自动/手动旋转模式
- ✅ 可调节旋转速度和立方体大小
- ✅ 实体/线框显示模式
- ✅ OrbitControls 交互
- ✅ Web Worker 解码
- ✅ 实时统计信息

### 服务器
- ✅ 并发 WebSocket 连接
- ✅ 低延迟流转发
- ✅ 线程安全的连接管理
- ✅ 静态文件服务

## H.264 编码实现

Rust 实现的 H.264 编码器包含以下核心模块：

### 1. SPS/PPS 参数集
- 序列参数集 (SPS): 包含视频分辨率、Profile、Level 等信息
- 图像参数集 (PPS): 包含量化参数、熵编码模式等

### 2. 帧内预测
- DC 预测模式：使用上方和左侧像素的平均值作为预测值
- 预测残差计算

### 3. 变换和量化
- Hadamard 变换：对 4x4 块进行变换
- 量化：根据 QP 参数压缩变换系数

### 4. 熵编码
- 指数哥伦布 (Exp-Golomb) 编码
- 语法元素的二进制表示
- NAL 单元封装

### 5. 输出格式
- Annex B 格式：使用 0x00000001 起始码
- 标准 H.264 比特流

## 注意事项

1. **HTTPS 要求**: 摄像头访问需要 HTTPS 或 localhost 环境
2. **浏览器兼容性**: 使用现代浏览器 (Chrome/Firefox/Edge)
3. **分辨率限制**: 编码器要求宽高为 16 的倍数（代码会自动调整）
4. **性能**: 纯软件编码，建议使用较低分辨率 (640x480) 和帧率 (15-30 FPS)
5. **防火墙**: 确保 8080 端口未被占用

## 故障排除

### 摄像头无法访问
- 检查浏览器权限设置
- 确保使用 HTTPS 或 localhost
- 尝试重新加载页面

### WASM 加载失败
- 确保 `frontend/pkg` 目录存在且包含编译后的文件
- 检查浏览器控制台错误信息
- 重新运行构建脚本

### WebSocket 连接失败
- 确保服务器正在运行
- 检查防火墙设置
- 确认服务器地址配置正确

### 视频卡顿
- 降低分辨率和帧率
- 检查网络带宽
- 关闭其他占用 CPU 的程序

## 扩展建议

1. **性能优化**:
   - 使用 SIMD 指令加速编码
   - 实现多线程编码
   - 添加 B 帧和 P 帧支持

2. **功能增强**:
   - 添加音频支持
   - 实现多路流转发
   - 添加录制功能
   - 支持更多分辨率

3. **错误恢复**:
   - 添加关键帧间隔控制
   - 实现丢包重传
   - 添加前向纠错 (FEC)

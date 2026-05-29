Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  实时视频流系统构建脚本" -ForegroundColor Cyan
Write-Host "========================================" -ForegroundColor Cyan
Write-Host ""

Write-Host "[1/4] 检查 Rust 环境..." -ForegroundColor Yellow
try {
    $rustc = rustc --version 2>&1
    if ($LASTEXITCODE -eq 0) {
        Write-Host "    $rustc" -ForegroundColor Green
    } else {
        throw "Rust 未安装"
    }
} catch {
    Write-Host "    错误: 未检测到 Rust 环境" -ForegroundColor Red
    Write-Host "    请访问 https://rustup.rs/ 安装 Rust" -ForegroundColor Red
    exit 1
}

Write-Host "[2/4] 检查 wasm-pack..." -ForegroundColor Yellow
try {
    $wasmpack = wasm-pack --version 2>&1
    if ($LASTEXITCODE -eq 0) {
        Write-Host "    $wasmpack" -ForegroundColor Green
    } else {
        throw "wasm-pack 未安装"
    }
} catch {
    Write-Host "    正在安装 wasm-pack..." -ForegroundColor Yellow
    cargo install wasm-pack
    if ($LASTEXITCODE -ne 0) {
        Write-Host "    错误: wasm-pack 安装失败" -ForegroundColor Red
        Write-Host "    请手动执行: cargo install wasm-pack" -ForegroundColor Red
        exit 1
    }
}

Write-Host "[3/4] 编译 Rust 为 WebAssembly..." -ForegroundColor Yellow
Set-Location rust-wasm-encoder
wasm-pack build --target web --out-dir ../frontend/pkg
if ($LASTEXITCODE -ne 0) {
    Write-Host "    错误: Rust 编译失败" -ForegroundColor Red
    exit 1
}
Set-Location ..
Write-Host "    WebAssembly 编译成功!" -ForegroundColor Green

Write-Host "[4/4] 编译 Go 服务器..." -ForegroundColor Yellow
try {
    $go = go version 2>&1
    if ($LASTEXITCODE -eq 0) {
        Write-Host "    $go" -ForegroundColor Green
        Set-Location go-server
        go mod tidy
        if ($LASTEXITCODE -ne 0) {
            Write-Host "    警告: go mod tidy 失败，尝试继续..." -ForegroundColor Yellow
        }
        go build -o ../stream-server.exe
        if ($LASTEXITCODE -ne 0) {
            Write-Host "    错误: Go 编译失败" -ForegroundColor Red
            exit 1
        }
        Set-Location ..
        Write-Host "    Go 服务器编译成功!" -ForegroundColor Green
    } else {
        throw "Go 未安装"
    }
} catch {
    Write-Host "    警告: 未检测到 Go 环境" -ForegroundColor Yellow
    Write-Host "    请安装 Go 后手动执行: cd go-server ; go build -o ../stream-server.exe" -ForegroundColor Yellow
}

Write-Host ""
Write-Host "========================================" -ForegroundColor Cyan
Write-Host "  构建完成!" -ForegroundColor Green
Write-Host "========================================" -ForegroundColor Cyan
Write-Host ""
Write-Host "运行步骤:" -ForegroundColor White
Write-Host "1. 启动服务器: .\stream-server.exe" -ForegroundColor White
Write-Host "2. 打开发送端: http://localhost:8080/sender.html" -ForegroundColor White
Write-Host "3. 打开接收端: http://localhost:8080/receiver.html" -ForegroundColor White
Write-Host ""

# 自托管手写识别

PaddleOCR 是手写识别的唯一工作进程，接收包含笔迹坐标的单行 JSON 请求。Rust 只发送笔迹坐标和相对时间，不发送题目或标准答案。工作进程将整词绘制成单张图并做字符级 CTC 解码。解码允许拉丁字母（含重音字母）、数字和拼写常用符号，要求结果至少含一个拉丁字母。无候选时返回空文本，识别结果仍由学生核对后提交。

模型是 PaddlePaddle 的 PP-OCRv6 medium recognition，ONNX 转换件来自 [RapidOCR v3.10.0](https://github.com/RapidAI/RapidOCR/blob/main/python/MODEL_LICENSES.md)，采用 Apache-2.0 许可。镜像构建和启动各核对一次模型摘要。运行只需要 CPU。

在开发机或 CI 为每次发布使用新标签构建 Linux x86_64 镜像。保留镜像摘要并将同一镜像导入服务主机。

```bash
docker buildx build --platform linux/amd64 --load \
  --tag tsz-handwriting-paddleocr:v6-medium-english-spelling-r1 ops/handwriting-paddleocr
```

在部署主机创建独立的 `tsz-paddleocr-private` Docker 网桥。容器用非 root 用户、只读根目录、无 Linux capabilities 运行，并将 `18767` 仅发布到主机回环地址。用 `--restart unless-stopped` 保持重启恢复。

```bash
docker network create tsz-paddleocr-private
docker run -d --name tsz-handwriting-paddleocr --restart unless-stopped \
  --network tsz-paddleocr-private --publish 127.0.0.1:18767:18767 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  --cpus 3 --memory 1g --pids-limit 64 \
  tsz-handwriting-paddleocr:v6-medium-english-spelling-r1 --bind 0.0.0.0
python3 ops/handwriting-paddleocr/smoke.py
```

工作进程验收通过后，在 Rust API 的配置中设置 `HANDWRITING_PADDLEOCR_ADDR=127.0.0.1:18767`。缺少该地址时手写识别关闭，拼写题可使用键盘。工作进程不可用时返回现有识别错误，笔迹保留供学生重试。

升级已接入 PaddleOCR 的测试服时，先在发布事务以外同时配置新地址和旧版二进制读取的地址，两者均指向 `127.0.0.1:18767`。新 API 通过原有发布流程上线并验证真实识别后，再清理旧引擎的环境变量和密钥注入。如果需要回退 API，过渡配置仍将旧版二进制接到 PaddleOCR。

`smoke.py` 用合成笔迹核对 `number` 和 `nunber` 的首个结果及八路并发。它不创建学生账号、练习或数据库记录。真实学生连笔仍可能被读错，由现有的可编辑答案框接收人工更正。

## 2026-12-06 测试服验收

- Linux x86_64 镜像 `v6-medium-20261206-r2` 的平台清单摘要为 `sha256:1ec06376190a2bf124b0972e168294338e0dd1b5ef289ddd87df9eef17da674a`，在本机构建后导入测试服。
- 容器重启后恢复识别。切换后使用已生效的回环地址重复八路请求，`number` 和 `nunber` 均保持原样，最慢 2.47 秒。API 就绪，公网手写接口对未登录请求返回 401。
- 学生截图在本机回放。两条错拼保留原样，两条正确拼写中有一条被读成 `nunber`。回放未创建测试账号、作答记录或学生样本副本。

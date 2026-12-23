# ocr/ — 离线取字引擎（RapidOCR-json）

随 RMB Browser 安装包分发的离线 OCR 运行时，供 MCP 工具 `browser_ocr`（以及后续界面「提取文字」）使用。

- `RapidOCR-json.exe` v1.1.0（Windows x64，内置 ONNX Runtime）— MIT，Copyright (c) 2023 hiroi-sora
  https://github.com/hiroi-sora/RapidOCR-json （许可全文 `LICENSE-RapidOCR-json.txt`）
- `models/ch_PP-OCRv3_det_infer.onnx`、`models/ch_ppocr_mobile_v2.0_cls_infer.onnx`、
  `models/rec_ch_PP-OCRv4_infer.onnx`、`models/dict_chinese.txt` — PaddleOCR PP-OCR 模型，Apache-2.0
  https://github.com/PaddlePaddle/PaddleOCR

运行方式（由 `src/ocr.rs` 调用，管道模式，不联网）：

```
RapidOCR-json.exe --models=models --ensureAscii=1 --det=ch_PP-OCRv3_det_infer.onnx \
  --cls=ch_ppocr_mobile_v2.0_cls_infer.onnx --rec=rec_ch_PP-OCRv4_infer.onnx \
  --keys=dict_chinese.txt --doAngle=0 --mostAngle=0 --maxSideLen=2048 --numThread=4
```

启动完成（约 0.3 s）后从 stdin 发送一行 `{"image_base64":"..."}`，stdout 返回一行
`{"code":100,"data":[{"box":[[x,y]...],"score":0.99,"text":"..."}]}`（`code=101` 表示没有文字）。

注意：`RapidOCR-json.exe` 通过 exe 文件名查找配置/模型，重命名后无法工作；`models/` 必须与 exe 同目录。

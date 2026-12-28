---
name: video-size-composer
description: 用本机 VideoSize Composer 的 vsc CLI 探测媒体、估算输出、批量压缩转码、识别并合并运动相机分段、无损截取、处理音频和图片序列。适用于用户要求按指定预设、画质、体积、分辨率、色彩、LUT 或全景设置导出本地媒体时。
---

# VideoSize Composer

使用与桌面版共用 Rust 编码器的独立控制台程序。Windows 便携包的 `vsc.exe` 与 `VideoSizeComposer.exe` 同目录。相对本技能目录可查找 `../../vsc.exe`，源码仓库中是 `../../dist/VideoSizeComposer/vsc.exe`，macOS 包内是 `../../../MacOS/vsc`。也可使用用户指定的安装目录或 PATH 中确认属于本工具的 `vsc`。找不到时查找项目的便携版产物。

## 调用

- `vsc tools` 查看 FFmpeg、ffprobe、可用编码器与 Insta360 SDK。用 `vsc presets` 读取当前安装保存的预设，按 `id` 引用。未传 `--preset` 时默认使用 H.265 CRF 23，`--crf N` 可指定 5–50 的画质值。
- `vsc probe INPUT...` 读取媒体信息。文件夹递归扫描，输出目录应放在输入目录外，避免重复导入。按用户指明的文件范围调用。
- `vsc plan [选项] INPUT...` 返回 `jobs` 中的输出路径、时长、预设和预计字节数，不写媒体。对于合并、批量命名或复杂编辑，先检查计划与用户目标是否一致。CRF 体积仅为估算。
- `vsc plan --sample --crf 23 INPUT` 会在保留区间试压 1–4 段普通视频，不生成试压文件。JSON 请求可传顶层 `"sample": true`。查看每项的 `estimatedBytes` 和 `estimateMethod`，`crf_fast` 是参数快估，`crf_sample` 使用实测编码包，`sample` 记录编码器、段数和秒数。抽样失败或不适用时查看 `sampleWarning`。`reservationBytes` 用于主输出磁盘预留。CRF 不保证文件小于指定体积，有硬上限时用 `target_size`。
- 去掉 `--sample` 或 JSON 顶层的 `sample`，将 `plan` 改为 `encode` 执行已获授权的导出。程序会检查空间、避开重名并逐项处理。用最终的 `results[].output` 和 `alphaOutput` 报告实际路径。只要求分析时停在探测或计划。

`stdout` 是单个 JSON 对象，`stderr` 逐行报告进度 JSON。分开读取两个流。退出码 0 表示成功，1 表示工具不可用或部分任务未成功，2 表示请求或预检失败。检查顶层 `ok`、`error` 和各项 `ok`、`status`、`message`。时间恢复失败时文件可能已生成，先核对路径再决定是否重试。

## 分段和截取

```powershell
& $vsc probe --merge 'D:\DCIM\GX010123.MP4' 'D:\DCIM\GX020123.MP4'
& $vsc plan --merge --codec copy --start 3 --end 85 --output-dir 'D:\Exports' 'D:\DCIM\GX010123.MP4' 'D:\DCIM\GX020123.MP4'
```

- `--merge` 只合并识别为连续的同目录原片。核对 `items[].segments` 或 `jobs[].item.segments` 的顺序和去重范围。未匹配的文件各自形成任务。若用户只要一条视频而计划仍有多项，查明缺段或格式差异，不能把多条输出当作合并完成。
- 时间以秒为单位。先合并再截取，`--end` 是绝对出点，0 表示片尾。每个独立任务都使用同一组时间参数。需要分别编辑时拆成多次请求。
- `copy` 保留源封装，直接复制视频流。未编辑音频时也复制原音轨。入点受关键帧影响，不承诺保留相机私有数据轨。不能处理未拼接 INSV、序列帧、Alpha 遮罩、缩放、裁切、调色或精确逐帧剪切。若无损接缝无法安全分割，告知用户限制，保留其对画质的选择。

## 视频音轨

在 JSON 顶层传入 `audioEdit`，先用 `plan` 确认输出路径和设置。使用 `settings.codec = "copy"` 时视频流直接复制，替换或混音只重新编码音频。

- `original` 保留原声，`mute` 移除所有音轨。这两种模式不传 `externalAudio`。
- `replace` 以 `externalAudio` 的第一条音轨替换原声，或为无声视频添加声音。不足补静音。
- `mix` 取原声和外接文件的第一条音轨混成一条。原声必须存在，两路音量为 0–200 的整数百分比，默认均为 100。外接音频从截取后的片段起点播放，结束后继续保留原声，超长部分截断。

```json
{
  "inputs": ["D:/DCIM/clip.mp4"],
  "settings": { "codec": "copy" },
  "externalAudio": "D:/Audio/recording.wav",
  "audioEdit": { "mode": "mix", "sourceVolume": 80, "externalVolume": 40 }
}
```

## 转码与 JSON

`--codec h265|h264|av1|prores` 指定视频编码。`--container recommended` 为前三种编码选择 MP4，其他编码跟随源视频。ProRes 遇到不兼容的源封装时可选择 MOV。音频输出可用 `--container m4a|wav|mp3`。导入序列用 `--sequence-fps 25` 配合任意一帧或文件夹，与 `--merge` 互斥。

复杂参数使用 `vsc plan --json FILE` 或 `vsc encode --json -`，后者从标准输入读取 UTF-8 JSON，不能再混用其他参数。示例将每个主视频压至 99 MB 以内。

```json
{
  "inputs": ["D:/Clips/A.mov"],
  "settings": {
    "codec": "h265", "outputContainer": "recommended",
    "resolutionMode": "short_edge", "shortEdge": 1080,
    "bitrateMode": "target_size", "targetSizeMb": 99,
    "outputMode": "single_folder", "outputDir": "D:/Exports",
    "namingMode": "suffix_prefix", "suffix": "_small", "keepTimes": true
  },
  "edits": {"trimStart": 2, "trimEnd": 0}
}
```

- 顶层可设 `preset`、`merge`、`sequenceFps`、`externalAudio`、`audioEdit`、`exportAlphaMask`、`sourceColorOverride`、`audioVisual`。路径优先用绝对路径，尤其是 LUT。
- `settings` 按 `vsc presets` 中的字段覆盖预设。`bitrateMode` 还支持 `crf` 配 `crf`（5–50，越小越清晰）、`source_multiplier` 配 `bitrateMultiplier`（0.3 表示 30%）和 `target_mbps` 配 `targetBitrateMbps`。目标体积按十进制 MB 计，Alpha 文件另计。
- `edits.crop` 使用偶数像素的 `x, y, width, height`，画幅用 `canvasWidth, canvasHeight, fit`（`contain` 或 `cover`）。全景须保留完整画面。INSV 转视频依赖官方 SDK。未明确要求时保持源色彩，避免根据疑似 HDR 标记强制转换。

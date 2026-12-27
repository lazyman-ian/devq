# 发布与验证

维护者通过 PR 更新版本号和更新日志，合并后在远端 main 的对应提交上创建新版本标签。工作流测试两种架构，生成校验和及构建来源证明。发布后如需修正安装包，使用新版本。

## 验证下载

从 [Releases](https://github.com/lazyman-ian/devq/releases) 下载对应架构的压缩包和同版本的 SHA256SUMS。安装 GitHub CLI，在下载目录下运行以下示例，按实际版本调整文件名和标签。

```sh
file=devq-2.1.0-aarch64-apple-darwin.tar.gz
awk -v name="$file" '$2 == name' SHA256SUMS | shasum -a 256 -c -
gh attestation verify "$file" --repo lazyman-ian/devq \
  --signer-workflow lazyman-ian/devq/.github/workflows/release.yml \
  --source-ref refs/tags/v2.1.0
```

GitHub 的证明用于确认构建来源，Apple Developer ID 签名和公证需另行核实。

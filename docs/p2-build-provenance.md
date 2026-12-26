# CI 制品和 Release 构建证明

构建证明表示 IronForge 观察到某次工作流执行上传这些字节，且同一次作业和流水线成功完成。发布者可将这些字节关联为同仓库、同提交的 Release 资产。系统信任实例运营方、调度数据库和 Runner 的执行结果。工作流、外部 Runner 与制品内容本身由各自的运营边界管理。构建证明不提供可重现构建、Runner 远程认证或第三方认证。

## 实例配置

设置实例规范的 `external_url`。构建来源端点接受 HTTPS，隔离联调可用回环 HTTP。使用只供服务读取的 Ed25519 PKCS#8 PEM，并将路径设置为 `IRONFORGE_BUILD_PROVENANCE_SIGNING_KEY_FILE`。构建签发密钥与用户 JWT、CI OIDC 和发布者私钥独立。配置时使用隔离的执行环境。允许裸机运行仓库脚本的内置 Runner 与服务共用操作系统用户权限，属于同一个信任边界。

签名的待签字节为 UTF-8 域前缀 `ironforge.build-provenance.v1\n`（末尾是换行）加返回的 `proof.statement` 原文。签名使用 Base64 编码的原始 Ed25519 签名字节。密钥 ID 是原始 32 字节公钥的 SHA-256 十六进制。客户端通过独立渠道获得受信公钥，签名响应不携带公钥。轮换时可原子替换 PEM 文件。旧证明维持原签名，验证端可以配置多个公钥，撤除旧公钥后相应签名变为不受信。

## 工作流到 Release

通过工作流专用 dispatch 端点选择固定工作流。签发只覆盖能追溯到该次明确选择的运行和单作业重跑。仍使用旧端点上传的制品、没有调度来源的历史任务、多工作流合并运行和重新解析配置的整个流水线重试保持未证明。

内置和外部 Runner 作业内用 `CI_JOB_TOKEN` 换取专用 audience `ironforge:artifact-upload:v1` 的 OIDC token，再向 `POST /api/v1/ci/provenance/artifacts` 发送二进制内容及 `X-Artifact-Name`。服务端校验短时身份并核对当前运行、作业、尝试、提交和 ref。使用同一个 token 重试同名同内容的上传会返回已有制品 ID，其他内容冲突。每个新制品需换取一个新 token。服务端仅保存已用 token 的随机 ID，原始凭据不持久化。

| 接口 | 现行权限 |
| --- | --- |
| `GET /repos/{owner}/{name}/build-provenance` | 仓库读权限，返回协议版本和签发配置状态 |
| `GET /repos/{owner}/{name}/artifacts/{artifact_id}/provenance` | 仓库读权限，制品必须来自当前仓库 |
| `GET /repos/{owner}/{name}/releases/assets/{asset_id}/provenance` | Release 资产读权限 |
| `PUT /repos/{owner}/{name}/releases/assets/{asset_id}/provenance` | Release 仓库写权限，PAT 仓库和 ref 限制仍生效 |

绑定请求只接收 `release_id` 和 `artifact_id`。签发前将上传记录与当前成功尝试比对，重新读取两个存储对象，比对大小和 SHA-256，并解析 Release Git 标签的实际对象和提交。签名覆盖实例、稳定仓库 ID、工作流路径和版本、流水线、尝试、作业、提交、ref、制品标识和摘要、签发时间、Release 目标及资产。相同关联重复提交为幂等操作。

绑定后的证据不受原 CI 制品的保留期影响。未绑定的过期或已删除制品不可用于新签发。替换发布资产使用新的资产 ID，不能沿用之前的绑定。改变标签对象、发布目标或签发时的仓库路径，都会使先前的绑定失效。服务端返回当前状态，验证端还会独立比较标签对象及下载或本地字节。CI OIDC、发布者签名、发布者信任和构建证明分别验证。

## 数据迁移和恢复

`m20261226_150001_build_provenance` 只增加两个表。旧制品及 Release 资产保持可读，没有回填。新表以原对象 ID 为主键，分别跟随 `artifacts`、`release_assets` 删除。已绑定的证明独立于临时 CI 制品。

升级前应成套备份数据库、仓库数据与 Blob 存储。该迁移拒绝自动降级，恢复到升级前状态使用停写时取得的备份；依附于已删除对象的证明只能从备份或事前导出恢复。

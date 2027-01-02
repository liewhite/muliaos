#!/bin/bash
# 构建服务端镜像，装进一台单机 k3s 并等它换好。
#   SSH='ssh admin@host' HOST=muliao.example.com NAMESPACE=muliao deploy/server/deploy.sh
# SSH 是能登上那台机器的命令（要有免密 sudo）。第一次部署前先建好配置：
#   kubectl -n $NAMESPACE create secret generic muliao-config --from-file=config.toml
# 表结构会自动升级而且退不回去，所以换之前先在卷里备份一份数据库，留最近 2 份。
# 要异地备份就再给 BACKUP_BUCKET（阿里云 OSS 的桶）、BACKUP_REGION（如 cn-shanghai）和 TIMEZONE，并先建好密钥：
#   kubectl -n $NAMESPACE create secret generic muliao-oss --from-env-file=oss.env
# 第一次之后手动验证一遍：kubectl -n $NAMESPACE create job --from=cronjob/backup-verify first
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${SSH:?}" "${HOST:?}" "${NAMESPACE:?}"
if [ -n "${BACKUP_BUCKET:-}" ]; then
  : "${BACKUP_REGION:?}" "${TIMEZONE:?}"
elif $SSH "kubectl -n $NAMESPACE get cronjob backup-verify >/dev/null 2>&1"; then
  echo "off-site backups are on: give BACKUP_BUCKET, BACKUP_REGION and TIMEZONE, or they stay on the old version" >&2
  exit 1
fi
tag=$(git rev-parse --short HEAD)$([ -z "$(git status --porcelain)" ] || date +-%m%d%H%M%S)
image=muliao-server:$tag
docker buildx build -q -f deploy/server/Dockerfile --platform linux/amd64 -t "$image" --load .
docker save "$image" | gzip -1 | $SSH 'gunzip | sudo k3s ctr -n k8s.io images import -' | tail -1
$SSH "kubectl get ns $NAMESPACE >/dev/null 2>&1 || kubectl create ns $NAMESPACE"
if $SSH "kubectl -n $NAMESPACE get deploy muliao >/dev/null 2>&1"; then
  $SSH "kubectl -n $NAMESPACE exec deploy/muliao -- muliao-server backup /etc/muliao/config.toml"
fi
sed -e "s|IMAGE|docker.io/library/$image|" -e "s|HOST|$HOST|" deploy/server/k8s.yaml | $SSH "kubectl -n $NAMESPACE apply -f -"
$SSH "kubectl -n $NAMESPACE rollout status deploy/muliao --timeout=900s"
if [ -n "${BACKUP_BUCKET:-}" ]; then
  # 那台机器不一定拉得到 Docker Hub，缺的从这里送过去
  for other in $(grep -oE 'docker.io/[^ ]+' deploy/server/backup.yaml | sort -u); do
    $SSH "sudo k3s ctr -n k8s.io images ls -q name==$other | grep -q ." && continue
    docker pull -q --platform linux/amd64 "$other"
    docker save --platform linux/amd64 "$other" | gzip -1 | $SSH 'gunzip | sudo k3s ctr -n k8s.io images import -' | tail -1
  done
  sum=$( (echo "$BACKUP_BUCKET $BACKUP_REGION"; sed '/^---$/q' deploy/server/backup.yaml) | shasum | cut -c1-12)
  sed -e "s|@IMAGE@|docker.io/library/$image|" -e "s|@BUCKET@|$BACKUP_BUCKET|" -e "s|@REGION@|$BACKUP_REGION|" \
    -e "s|@TIMEZONE@|$TIMEZONE|" -e "s|@SUM@|$sum|" \
    deploy/server/backup.yaml | $SSH "kubectl -n $NAMESPACE apply -f -"
  $SSH "kubectl -n $NAMESPACE rollout status deploy/litestream --timeout=120s"
  # 从这时起，很久没有验证成功就会通知用户
  $SSH "kubectl -n $NAMESPACE exec deploy/muliao -- muliao-server backup mark /etc/muliao/config.toml"
fi
# 旧镜像留两个，好退回去
$SSH "sudo k3s ctr -n k8s.io images ls -q name~=library/muliao-server | grep -v ':$tag\$' | head -n -2 | xargs -r sudo k3s ctr -n k8s.io images rm" >/dev/null || true
echo "deployed $image to https://$HOST"

#!/bin/bash
# 构建服务端镜像，装进一台单机 k3s 并等它换好。
#   SSH='ssh admin@host' HOST=muliao.example.com NAMESPACE=muliao deploy/server/deploy.sh
# SSH 是能登上那台机器的命令（要有免密 sudo）。第一次部署前先建好配置：
#   kubectl -n $NAMESPACE create secret generic muliao-config --from-file=config.toml
# 表结构会自动升级而且退不回去，所以换之前先在卷里备份一份数据库，留最近 5 份。
set -euo pipefail
cd "$(dirname "$0")/../.."
: "${SSH:?}" "${HOST:?}" "${NAMESPACE:?}"
tag=$(git rev-parse --short HEAD)$([ -z "$(git status --porcelain)" ] || date +-%m%d%H%M%S)
image=muliao-server:$tag
docker buildx build -q -f deploy/server/Dockerfile --platform linux/amd64 -t "$image" --load .
docker save "$image" | gzip -1 | $SSH 'gunzip | sudo k3s ctr -n k8s.io images import -' | tail -1
$SSH "kubectl get ns $NAMESPACE >/dev/null 2>&1 || kubectl create ns $NAMESPACE"
if $SSH "kubectl -n $NAMESPACE get deploy muliao >/dev/null 2>&1"; then
  $SSH "kubectl -n $NAMESPACE exec deploy/muliao -- muliao-server backup /etc/muliao/config.toml"
fi
sed -e "s|IMAGE|docker.io/library/$image|" -e "s|HOST|$HOST|" deploy/server/k8s.yaml | $SSH "kubectl -n $NAMESPACE apply -f -"
$SSH "kubectl -n $NAMESPACE rollout status deploy/muliao --timeout=120s"
# 旧镜像留两个，好退回去
$SSH "sudo k3s ctr -n k8s.io images ls -q name~=library/muliao-server | grep -v ':$tag\$' | head -n -2 | xargs -r sudo k3s ctr -n k8s.io images rm" >/dev/null || true
echo "deployed $image to https://$HOST"

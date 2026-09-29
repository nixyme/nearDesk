#!/bin/bash
# 上游那份"用 ImageMagick 从一张 PNG 缩出所有尺寸"的做法已作废：那样小尺寸会失去
# 逐档调过的光学缝（见 res/brand/README.md「小尺寸的光学缝」），而且本机没有 ImageMagick。
#
# 图标现在由 res/brand 的生成器产出（Python + Pillow，不需要矢量工具）：
exec python "$(dirname "$0")/brand/gen.py" icons "$@"

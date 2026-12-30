# 2026 regional OS kernel contest. The equivalent Educg image is
# docker.educg.net/cg/os-contest:20260510.
FROM zhouzhouyi/os-contest:20260510

WORKDIR /work
ENV ALPHAOS_OFFLINE=1
COPY . .
CMD ["make", "all"]

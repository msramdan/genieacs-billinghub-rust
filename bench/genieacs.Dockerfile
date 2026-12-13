# GenieACS reference stack for the benchmark (official npm package, no changes).
FROM node:20-bookworm-slim
ARG GENIEACS_VERSION=1.2.16
RUN npm install -g --omit=dev genieacs@${GENIEACS_VERSION} && npm cache clean --force
ENV GENIEACS_MONGODB_CONNECTION_URL=mongodb://mongo:27017/genieacs \
    GENIEACS_EXT_DIR=/opt/genieacs/ext \
    GENIEACS_CWMP_WORKER_PROCESSES=2 \
    GENIEACS_NBI_WORKER_PROCESSES=2 \
    GENIEACS_UI_JWT_SECRET=bench-only
RUN mkdir -p /opt/genieacs/ext
EXPOSE 7547 7557
CMD ["sh", "-c", "genieacs-cwmp & genieacs-nbi & wait"]

# syntax=docker/dockerfile:1
#
# The rustroute route viewer: the built TanStack Start app on Node, served by srvx.
#
# Everything is configured when the container starts, never at build time:
#
#   RUSTROUTE_SERVE       rustroute serve URLs the viewer asks, comma separated (URL or NAME=URL)
#   RUSTROUTE_PUBLIC_API  the same servers as the browser reaches them, for the API docs page
#   RUSTROUTE_TILES       Martin's URL as the browser reaches it, for the rustile base map
#   RUSTROUTE_BASE        the default base map: rustile, positron or liberty
#   RUSTROUTE_OUT         where review reports are written and overlays read (default /data)
#   PORT                  the port to listen on (default 8090)
#
#   docker run --rm -p 8090:8090 -e RUSTROUTE_SERVE=http://host.docker.internal:8091 \
#     -e RUSTROUTE_PUBLIC_API=http://127.0.0.1:8091 quay.io/frozenbug/rustroute-viewer
#
# The JavaScript is the same on every architecture, so it is built once on the build
# machine's platform and copied into each target's image. The server bundle includes its
# dependencies (vite.config.ts), so the image needs only dist/ and srvx, no node_modules.

FROM --platform=$BUILDPLATFORM node:26-alpine AS build
WORKDIR /app
COPY package.json package-lock.json ./
RUN --mount=type=cache,target=/root/.npm npm ci --no-fund --no-audit
COPY . .
RUN npm run build

FROM node:26-alpine
WORKDIR /app
ENV NODE_ENV=production PORT=8090 RUSTROUTE_OUT=/data
COPY --from=build /app/node_modules/srvx ./node_modules/srvx
COPY --from=build /app/dist ./dist
RUN mkdir -p /data && chown node:node /data
USER node
VOLUME /data
EXPOSE 8090
CMD ["sh", "-c", "exec node node_modules/srvx/bin/srvx.mjs serve --prod --static ../client --entry dist/server/server.js --port \"$PORT\""]

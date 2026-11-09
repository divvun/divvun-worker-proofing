build-linux:
    cross build --target x86_64-unknown-linux-gnu --release

build-docker:
    docker build --platform linux/amd64 -t ghcr.io/divvun/divvun-worker-proofing:latest .

push-docker:
    docker push ghcr.io/divvun/divvun-worker-proofing:latest

docker: build-docker push-docker

#!/bin/bash
# Run as root in the disposable workload guest before starting Canaveral.
set -euo pipefail
umask 077
export LC_ALL=C
unset TAR_OPTIONS

address=${1:?missing guest registry address}
[[ $address == 10.77.0.1 ]]
port=5443
read -r app < /mnt/app
case "$app" in
    hello) entrypoint='["/hello","serve"]' ;;
    trio) entrypoint='["/trio"]' ;;
    postgres) entrypoint='["/usr/lib/postgresql/17/bin/postgres"]' ;;
    ntfy) entrypoint='["/ntfy","serve","--listen-http",":8080","--cache-file","/data/messages.db"]' ;;
    *) exit 2 ;;
esac
repository=workload/$app
state=/run/canaveral-workload-registry
unit=canaveral-workload-registry.service
trust_bundle=/etc/ssl/certs/ca-certificates.crt
manifest_type=application/vnd.oci.image.manifest.v1+json

die() {
    printf 'workload registry: %s\n' "$*" >&2
    exit 1
}

digest() {
    local sum
    sum=$(sha256sum < "$1") || return
    printf 'sha256:%s\n' "${sum%% *}"
}

if [[ ${2:-} == respond ]]; then
    # Match exact paths without opening any client-supplied filename.
    read -r method path _
    while IFS= read -r line && [[ $line != $'\r' ]]; do :; done
    case "$method $path" in
        "GET /v2/$repository/manifests/$(digest manifest.json)") file=manifest.json ;;
        "GET /v2/$repository/blobs/$(digest config.json)") file=config.json ;;
        "GET /v2/$repository/blobs/$(digest layer.tar)") file=layer.tar ;;
        *)
            printf 'HTTP/1.1 404 Not Found\r\nConnection: close\r\nContent-Length: 0\r\n\r\n'
            exit ;;
    esac
    type=application/octet-stream
    if [[ $file == manifest.json ]]; then type=$manifest_type; fi
    printf 'HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: %s\r\nContent-Length: %s\r\nDocker-Content-Digest: %s\r\n\r\n' \
        "$type" "$(stat -c %s "$file")" "$(digest "$file")"
    cat "$file"
    exit
fi

[[ $EUID == 0 ]] || die 'run this script as root'
for command in tar jq sha256sum stat install mv openssl flock mount mountpoint socat curl systemd-run; do
    command -v "$command" >/dev/null || die "missing command: $command"
done
[[ -s $trust_bundle ]] || die "missing CA bundle: $trust_bundle"
[[ -s /mnt/$app ]] || die 'missing workload executable'

install -d -m 0700 "$state"
exec 9>"$state/lock"
flock -x 9
cd "$state"

# Fix the tar metadata and omit timestamps from the JSON so the same binary
# produces the same digest after a reboot, independently of the TLS identity.
if [[ $app == postgres ]]; then
    # The server needs its dynamic loader, libraries and PostgreSQL share files.
    cp /mnt/postgres layer.tar
else
    install -m 0755 "/mnt/$app" "$app"
    tar --format=ustar --blocking-factor=1 --mtime=@0 --owner=0 --group=0 \
        --numeric-owner --mode=0755 -cf layer.tar "$app"
fi
layer_digest=$(digest layer.tar)
jq -cn --arg layer "$layer_digest" --argjson entrypoint "$entrypoint" '{
    architecture: "arm64", os: "linux", config: {Entrypoint: $entrypoint},
    rootfs: {type: "layers", diff_ids: [$layer]}
}' > config.json
config_digest=$(digest config.json)
jq -cn --arg type "$manifest_type" \
    --arg config "$config_digest" --argjson config_size "$(stat -c %s config.json)" \
    --arg layer "$layer_digest" --argjson layer_size "$(stat -c %s layer.tar)" '{
    schemaVersion: 2, mediaType: $type,
    config: {mediaType: "application/vnd.oci.image.config.v1+json",
             digest: $config, size: $config_size},
    layers: [{mediaType: "application/vnd.oci.image.layer.v1.tar",
              digest: $layer, size: $layer_size}]
}' > manifest.json
manifest_digest=$(digest manifest.json)

if [[ ! -s ca-bundle.crt ]]; then
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out ca.key
    openssl req -new -x509 -key ca.key -days 7 -subj '/CN=Canaveral workload test CA' \
        -addext 'basicConstraints=critical,CA:TRUE,pathlen:0' \
        -addext 'keyUsage=critical,keyCertSign,cRLSign' -out ca.crt
    openssl genpkey -algorithm EC -pkeyopt ec_paramgen_curve:prime256v1 -out server.key
    openssl req -new -key server.key -subj "/CN=$address" -out server.csr
    cat > server.ext <<EOF
basicConstraints=critical,CA:FALSE
keyUsage=critical,digitalSignature
extendedKeyUsage=serverAuth
subjectAltName=IP:$address
EOF
    openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
        -days 7 -extfile server.ext -out server.crt
    {
        cat "$trust_bundle"
        printf '\n'
        cat ca.crt
    } > ca-bundle.new
    # Other processes may read the public trust bundle through the bind mount.
    chmod 0644 ca-bundle.new
    mv -T ca-bundle.new ca-bundle.crt
fi

if mountpoint -q "$trust_bundle"; then
    [[ $trust_bundle -ef ca-bundle.crt ]] || die "another mount owns $trust_bundle"
else
    # Mount from the caller's root shell so the Canaveral services see it.
    mount --bind "$state/ca-bundle.crt" "$trust_bundle"
fi
mount -o remount,bind,ro "$trust_bundle"

# socat terminates TLS. The handler serves only the three immutable objects.
systemd-run --collect --unit="$unit" --property=UMask=0077 --property="WorkingDirectory=$state" \
    /usr/bin/socat -T 10 "OPENSSL-LISTEN:$port,bind=$address,cert=server.crt,key=server.key,verify=0,fork" \
    "EXEC:/bin/bash /mnt/registry.sh $address respond"
curl -fsS --noproxy '*' --cacert ca.crt --retry 5 --retry-connrefused --retry-delay 1 --max-time 4 \
    "https://$address:$port/v2/$repository/manifests/$manifest_digest" -o served.json
[[ $(digest served.json) == "$manifest_digest" ]] || die 'registry manifest mismatch'

jq -cn --arg reference "$address:$port/$repository@$manifest_digest" '[{
    project: {
        organisationId: "10000000-0000-4000-8000-000000000001",
        projectId: "10000000-0000-4000-8000-000000000002"
    },
    imageId: "10000000-0000-4000-8000-000000000004",
    reference: $reference
}]' > imports.new
mv -T imports.new /run/imports.json

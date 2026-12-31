# A throwaway SSH server for tests. run.ps1 publishes it on 127.0.0.1 only.
# The passwords below protect nothing: the server holds only test files.
FROM debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends openssh-server sudo && rm -rf /var/lib/apt/lists/*
RUN set -e; mkdir -p /run/sshd; \
    for u in key secret unicode asks; do useradd -m -s /bin/sh $u; done; \
    printf '%s\n' 'key:unused-Key1' 'secret:right-Pass1' 'unicode:pässwörd €1' 'asks:right-Asks1' | chpasswd; \
    echo 'key ALL=(ALL) NOPASSWD: ALL' > /etc/sudoers.d/key; \
    echo 'secret ALL=(ALL) ALL' > /etc/sudoers.d/secret; \
    printf '%s\n' 'PermitRootLogin no' 'PasswordAuthentication yes' \
      'Match User asks' '  KbdInteractiveAuthentication yes' '  AuthenticationMethods keyboard-interactive' \
      > /etc/ssh/sshd_config.d/test.conf; \
    head -c 200M /dev/urandom > /srv/big.bin; chmod 644 /srv/big.bin; chmod 777 /srv; \
    /usr/sbin/sshd -t
CMD ["/usr/sbin/sshd", "-D", "-e"]

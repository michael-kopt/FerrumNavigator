# A throwaway WebDAV server for tests. run.ps1 publishes it on 127.0.0.1 only.
# The password below protects nothing: the server holds only test files.
FROM debian:stable-slim
RUN apt-get update && apt-get install -y --no-install-recommends apache2 apache2-utils openssl && rm -rf /var/lib/apt/lists/*
RUN set -e; a2enmod -q dav dav_fs ssl auth_basic; \
    mkdir -p "/srv/dav/my files" /var/lock/dav; chown -R www-data: /srv/dav /var/lock/dav; \
    htpasswd -bc /etc/apache2/users ann right; \
    openssl req -x509 -newkey rsa:2048 -nodes -days 30 -subj /CN=fn-dav-test -keyout /etc/apache2/key.pem -out /etc/apache2/cert.pem 2>/dev/null; \
    printf '%s\n' 'ServerName fn-dav-test' 'DavLockDB /var/lock/dav/lock' 'Alias /dav /srv/dav' \
      '<Directory /srv/dav>' '  Dav On' '  AuthType Basic' '  AuthName test' '  AuthUserFile /etc/apache2/users' '  Require valid-user' '</Directory>' \
      '<VirtualHost *:80>' '</VirtualHost>' \
      '<VirtualHost *:443>' '  SSLEngine on' '  SSLCertificateFile /etc/apache2/cert.pem' '  SSLCertificateKeyFile /etc/apache2/key.pem' '</VirtualHost>' \
      > /etc/apache2/sites-available/000-default.conf; \
    apachectl configtest
CMD ["apachectl", "-D", "FOREGROUND"]

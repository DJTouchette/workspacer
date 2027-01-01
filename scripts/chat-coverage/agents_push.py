"""A web push service on this machine: a proxy that answers for
https://push.example with its own certificate, and a phone that reads what
arrives. The hub takes it for a real one (it only sends over https)."""
import base64, http.client, json, os, socket, ssl, subprocess, threading
from cryptography.hazmat.primitives import hashes, serialization
from cryptography.hazmat.primitives.asymmetric import ec
from cryptography.hazmat.primitives.ciphers.aead import AESGCM
from cryptography.hazmat.primitives.kdf.hkdf import HKDF

b64 = lambda b: base64.urlsafe_b64encode(b).decode().rstrip('=')


class Phone:
    def __init__(self, root):
        self.got = []
        ssl_dir = lambda name: root + '/push-' + name
        self.ca, self.crt, self.pem = ssl_dir('ca.crt'), ssl_dir('leaf.crt'), ssl_dir('leaf.pem')
        def openssl(*args): subprocess.run(['openssl', *args], check=True, capture_output=True)
        # rustls takes no certificate that is an authority too for a server's.
        openssl('req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-keyout', ssl_dir('ca.pem'), '-out', self.ca, '-days', '30', '-subj', '/CN=Coverage CA', '-addext', 'basicConstraints=critical,CA:TRUE')
        openssl('req', '-newkey', 'rsa:2048', '-nodes', '-keyout', self.pem, '-out', ssl_dir('leaf.csr'), '-subj', '/CN=push.example')
        with open(ssl_dir('ext'), 'w') as f: f.write('subjectAltName=DNS:push.example\nbasicConstraints=CA:FALSE\n')
        openssl('x509', '-req', '-in', ssl_dir('leaf.csr'), '-CA', self.ca, '-CAkey', ssl_dir('ca.pem'), '-CAcreateserial', '-days', '30', '-extfile', ssl_dir('ext'), '-out', self.crt)
        self.key, self.auth = ec.generate_private_key(ec.SECP256R1()), os.urandom(16)
        self.public = self.key.public_key().public_bytes(serialization.Encoding.X962, serialization.PublicFormat.UncompressedPoint)
        self.server = socket.create_server(('127.0.0.1', 0)); self.port = self.server.getsockname()[1]
        threading.Thread(target=self.serve, daemon=True).start()

    def env(self): return {'HTTPS_PROXY': 'http://127.0.0.1:%d' % self.port, 'https_proxy': 'http://127.0.0.1:%d' % self.port, 'SSL_CERT_FILE': self.ca}
    def subscription(self): return {'endpoint': 'https://push.example/phone', 'keys': {'p256dh': b64(self.public), 'auth': b64(self.auth)}}

    def serve(self):
        while True:
            c, _ = self.server.accept()
            threading.Thread(target=self.one, args=(c,), daemon=True).start()

    def one(self, c):
        try:
            head = b''
            while b'\r\n\r\n' not in head: head += c.recv(4096) or b'\r\n\r\n'
            if not head.startswith(b'CONNECT push.example:443'): return c.sendall(b'HTTP/1.1 403 No\r\nContent-Length: 0\r\n\r\n')
            c.sendall(b'HTTP/1.1 200 OK\r\n\r\n')
            context = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER); context.load_cert_chain(self.crt, self.pem); context.set_alpn_protocols(['http/1.1'])
            s = context.wrap_socket(c, server_side=True); f = s.makefile('rb')
            while f.readline():
                headers = http.client.parse_headers(f); body = f.read(int(headers['Content-Length'] or 0))
                self.got.append(json.loads(self.open(body)))
                s.sendall(b'HTTP/1.1 201 Created\r\nContent-Length: 0\r\n\r\n')
        except Exception as e: self.got.append({'error': repr(e)})
        finally: c.close()

    def open(self, body):
        """RFC 8291."""
        salt, n = body[:16], body[20]; sender, sealed = body[21:21 + n], body[21 + n:]
        shared = self.key.exchange(ec.ECDH(), ec.EllipticCurvePublicKey.from_encoded_point(ec.SECP256R1(), sender))
        derive = lambda salt, secret, info, size: HKDF(hashes.SHA256(), size, salt, info).derive(secret)
        secret = derive(self.auth, shared, b'WebPush: info\0' + self.public + sender, 32)
        text = AESGCM(derive(salt, secret, b'Content-Encoding: aes128gcm\0', 16)).decrypt(derive(salt, secret, b'Content-Encoding: nonce\0', 12), sealed, None)
        return text.rstrip(b'\0')[:-1]

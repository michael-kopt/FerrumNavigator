// A small WebDAV server for the suite "webdav": one folder, one user, only on
// 127.0.0.1. With a certificate it speaks HTTPS.
using System; using System.Collections.Generic; using System.IO; using System.Linq; using System.Net; using System.Net.Security;
using System.Net.Sockets; using System.Security.Cryptography; using System.Security.Cryptography.X509Certificates; using System.Text; using System.Threading;

public class DavServer {
    readonly string root; readonly X509Certificate2 cert; readonly TcpListener listener;
    readonly List<TcpClient> clients = new List<TcpClient>();
    public readonly List<string> Asked = new List<string>();
    public int Port { get { return ((IPEndPoint)listener.LocalEndpoint).Port; } }
    /// Downloads end after this many bytes, once.
    public int CutAfter = -1;
    public string Print { get { return BitConverter.ToString(SHA256.HashData(cert.RawData)).Replace('-', ':'); } }

    public DavServer(string root, bool secure) {
        this.root = root;
        if (secure) {
            using var key = RSA.Create(2048);
            var request = new CertificateRequest("CN=fn-dav-test", key, HashAlgorithmName.SHA256, RSASignaturePadding.Pkcs1);
            var made = request.CreateSelfSigned(DateTimeOffset.Now.AddDays(-1), DateTimeOffset.Now.AddDays(1));
            cert = X509CertificateLoader.LoadPkcs12(made.Export(X509ContentType.Pfx), null);
        }
        listener = new TcpListener(IPAddress.Loopback, 0); listener.Start();
        new Thread(() => { try { while (true) { var c = listener.AcceptTcpClient(); lock (clients) clients.Add(c); new Thread(() => Serve(c)) { IsBackground = true }.Start(); } } catch { } }) { IsBackground = true }.Start();
    }
    public void Stop() { listener.Stop(); lock (clients) foreach (var c in clients) c.Close(); }

    void Serve(TcpClient client) {
        try {
            Stream stream = client.GetStream();
            if (cert != null) { var tls = new SslStream(stream); tls.AuthenticateAsServer(cert); stream = tls; }
            while (One(stream)) { }
        } catch { }
        client.Close();
    }
    static string Line(Stream s) {
        var bytes = new List<byte>(); int b;
        while ((b = s.ReadByte()) >= 0) { if (b == '\n') return Encoding.UTF8.GetString(bytes.ToArray()).TrimEnd('\r'); bytes.Add((byte)b); }
        return null;
    }
    static void Say(Stream s, int status, string more = "", string body = "") {
        var bytes = Encoding.UTF8.GetBytes(body);
        s.Write(Encoding.UTF8.GetBytes($"HTTP/1.1 {status} X\r\nContent-Length: {bytes.Length}\r\n{more}\r\n")); s.Write(bytes); s.Flush();
    }
    string Local(string target) {
        var parts = target.Split('/').Where(p => p != "").Select(Uri.UnescapeDataString);
        return parts.Aggregate(root, Path.Combine);
    }
    static string Item(string path, string href) {
        bool dir = Directory.Exists(path);
        var text = dir ? "<D:resourcetype><D:collection/></D:resourcetype>" : $"<D:resourcetype/><D:getcontentlength>{new FileInfo(path).Length}</D:getcontentlength>";
        text += $"<D:getlastmodified>{File.GetLastWriteTimeUtc(path):R}</D:getlastmodified><D:quota-available-bytes>3000000000</D:quota-available-bytes><D:quota-used-bytes>1000000000</D:quota-used-bytes>";
        return $"<D:response><D:href>{href}</D:href><D:propstat><D:prop>{text}</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>";
    }
    bool One(Stream s) {
        var first = Line(s); if (string.IsNullOrEmpty(first)) return false;
        var words = first.Split(' '); var headers = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        for (string line; !string.IsNullOrEmpty(line = Line(s));) { var at = line.IndexOf(':'); headers[line.Substring(0, at)] = line.Substring(at + 1).Trim(); }
        lock (Asked) Asked.Add(words[0] + " " + words[1]);
        string Head(string name) => headers.TryGetValue(name, out var v) ? v : "";
        long length = long.TryParse(Head("Content-Length"), out var l) ? l : 0;
        string path = Local(words[1]), temp = null;
        bool ok = Head("Authorization") == "Basic " + Convert.ToBase64String(Encoding.UTF8.GetBytes("ann:right"));
        bool put = words[0] == "PUT", taken = put && Head("If-None-Match") == "*" && File.Exists(path);
        using (Stream to = put && ok && !taken ? File.Create(temp = path + ".incoming") : Stream.Null) {
            var piece = new byte[65536];
            while (length > 0) { int n = s.Read(piece, 0, (int)Math.Min(length, piece.Length)); if (n == 0) return false; to.Write(piece, 0, n); length -= n; }
        }
        if (!ok) { Say(s, 401, "WWW-Authenticate: Basic realm=\"test\"\r\n"); return true; }
        bool dir = Directory.Exists(path), there = dir || File.Exists(path);
        switch (words[0]) {
            case "PROPFIND":
                if (!there) { Say(s, 404); break; }
                var self = words[1].TrimEnd('/') + (dir ? "/" : ""); var text = Item(path, self);
                if (dir && Head("Depth") == "1") foreach (var p in Directory.GetFileSystemEntries(path)) if (!p.EndsWith(".incoming")) text += Item(p, self + Uri.EscapeDataString(Path.GetFileName(p)));
                Say(s, 207, "Content-Type: application/xml\r\n", "<?xml version=\"1.0\"?><D:multistatus xmlns:D=\"DAV:\">" + text + "</D:multistatus>"); break;
            case "GET":
                if (!File.Exists(path)) { Say(s, 404); break; }
                using (var f = new FileStream(path, FileMode.Open, FileAccess.Read, FileShare.ReadWrite | FileShare.Delete)) {
                    long from = Head("Range").StartsWith("bytes=") ? long.Parse(Head("Range").Substring(6).TrimEnd('-')) : 0, all = f.Length;
                    if (from > 0 && from >= all) { Say(s, 416); break; }
                    f.Position = from; var range = from > 0 ? $"Content-Range: bytes {from}-{all - 1}/{all}\r\n" : "";
                    s.Write(Encoding.UTF8.GetBytes($"HTTP/1.1 {(from > 0 ? 206 : 200)} X\r\nContent-Length: {all - from}\r\nETag: \"{all}\"\r\n{range}\r\n"));
                    int cut = Interlocked.Exchange(ref CutAfter, all > 1000000 ? -1 : CutAfter);
                    if (cut >= 0 && all > 1000000) { var part = new byte[cut]; f.ReadExactly(part); s.Write(part); s.Flush(); return false; }
                    f.CopyTo(s); s.Flush();
                } break;
            case "PUT":
                if (taken) { Say(s, 412); break; }
                File.Move(temp, path, true); Say(s, there ? 204 : 201); break;
            case "MKCOL": if (there) Say(s, 405); else { Directory.CreateDirectory(path); Say(s, 201); } break;
            case "DELETE": if (!there) Say(s, 404); else { if (dir) Directory.Delete(path, true); else File.Delete(path); Say(s, 204); } break;
            case "MOVE":
                var target = Local(new Uri(Head("Destination")).AbsolutePath); bool old = File.Exists(target) || Directory.Exists(target);
                if (!there) Say(s, 404); else if (old && Head("Overwrite") == "F") Say(s, 412);
                else { if (dir) Directory.Move(path, target); else File.Move(path, target, true); Say(s, old ? 204 : 201); } break;
            default: Say(s, 405); break;
        }
        return true;
    }
}

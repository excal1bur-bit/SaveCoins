using System;
using System.Collections.Generic;
using System.IO;
using System.Net;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using SaveCoins.Core;

namespace SaveCoins.Network
{
    internal static class Program
    {
        private static int Main(string[] args)
        {
            if (args == null || args.Length == 0)
            {
                PrintHelp();
                return 1;
            }

            int port = 9333;
            for (int i = 0; i < args.Length - 1; i++)
            {
                if (string.Equals(args[i], "--port", StringComparison.OrdinalIgnoreCase))
                {
                    if (!int.TryParse(args[i + 1], out port) || port < 1024 || port > 65535)
                    {
                        Console.Error.WriteLine("Ungueltiger Port.");
                        return 1;
                    }
                }
            }

            List<string> seeds = new List<string>();
            for (int i = 0; i < args.Length - 1; i++)
            {
                if (string.Equals(args[i], "--seed", StringComparison.OrdinalIgnoreCase))
                {
                    seeds.Add(args[i + 1]);
                }
            }

            for (int i = 0; i < args.Length - 1; i++)
            {
                if (string.Equals(args[i], "--commands", StringComparison.OrdinalIgnoreCase))
                {
                    Console.SetIn(new StreamReader(args[i + 1]));
                }
            }

            string torProxy = null;
            string advertise = null;
            int rpcPort = 0;
            for (int i = 0; i < args.Length - 1; i++)
            {
                if (string.Equals(args[i], "--tor", StringComparison.OrdinalIgnoreCase))
                {
                    torProxy = args[i + 1];
                }
                if (string.Equals(args[i], "--advertise", StringComparison.OrdinalIgnoreCase))
                {
                    advertise = args[i + 1];
                }
                if (string.Equals(args[i], "--rpc-port", StringComparison.OrdinalIgnoreCase))
                {
                    if (!int.TryParse(args[i + 1], out rpcPort) || rpcPort < 0 || rpcPort > 65535)
                    {
                        Console.Error.WriteLine("Ungueltiger RPC-Port.");
                        return 1;
                    }
                }
            }

            Node node = new Node(port, seeds, torProxy, advertise, rpcPort);
            node.Start();
            node.Run();
            return 0;
        }

        private static void PrintHelp()
        {
            Console.WriteLine("SaveCoins P2P Node (Mesh / torrent-artiger Blocktransfer)");
            Console.WriteLine();
            Console.WriteLine("  SaveCoins.Node.exe --port <port> [--seed host:port] ...");
            Console.WriteLine("                     [--tor 127.0.0.1:9050] [--advertise <name>.onion:<port>]");
            Console.WriteLine("                     [--rpc-port <port>] [--commands <file>]");
            Console.WriteLine();
            Console.WriteLine("Interaktive Kommandos: help, status, chain, peers, connect <host:port>,");
            Console.WriteLine("                       mine [--message <text>] [--difficulty <n>], quit");
        }
    }

    internal sealed class BlockRecord
    {
        public int Height;
        public byte[] Header;
        public byte[] Hash;
        public string HeaderHex;
        public string HashHex;
        public int Difficulty;
        public ulong Nonce;
        public long Timestamp;
        public string Coinbase;
    }

    internal sealed class Peer
    {
        public string Endpoint;
        public TcpClient Client;
        public NetworkStream Stream;
        public StreamReader Reader;
        public StreamWriter Writer;
        public readonly object SendLock = new object();
        public volatile bool Alive;
    }

    internal sealed class Node
    {
        private static readonly object ConsoleLock = new object();

        private readonly int _port;
        private readonly List<string> _seeds;
        private readonly string _torProxy;
        private readonly string _advertise;
        private readonly int _rpcPort;
        private readonly string _nodeId = Guid.NewGuid().ToString("N");
        private readonly object _sync = new object();
        private readonly object _peerLock = new object();
        private readonly object _knownLock = new object();
        private readonly object _mempoolLock = new object();
        private readonly List<BlockRecord> _chain = new List<BlockRecord>();
        private readonly Dictionary<string, Peer> _peers = new Dictionary<string, Peer>();
        private readonly HashSet<string> _known = new HashSet<string>();
        private readonly HashSet<string> _mempool = new HashSet<string>();

        private TcpListener _listener;
        private TcpListener _rpcListener;
        private Thread _acceptThread;
        private Thread _maintenanceThread;
        private Thread _rpcThread;
        private volatile bool _running;
        private string _chainPath;

        public Node(int port, List<string> seeds, string torProxy, string advertise, int rpcPort)
        {
            _port = port;
            _seeds = seeds ?? new List<string>();
            _torProxy = NormaliseProxy(torProxy);
            _advertise = string.IsNullOrEmpty(advertise) ? null : advertise.Trim();
            _rpcPort = rpcPort;
            _chainPath = Path.Combine(AppDomain.CurrentDomain.BaseDirectory, "chain.dat");
        }

        private static string NormaliseProxy(string value)
        {
            if (string.IsNullOrEmpty(value)) return null;
            int colon = value.LastIndexOf(':');
            int port;
            if (colon <= 0 || !int.TryParse(value.Substring(colon + 1), out port) ||
                port < 1 || port > 65535)
            {
                return null;
            }
            return value.Trim();
        }

        private string SelfEndpoint
        {
            get { return _advertise ?? ("127.0.0.1:" + _port); }
        }

        private bool IsSelf(string endpoint)
        {
            if (string.Equals(endpoint, SelfEndpoint, StringComparison.OrdinalIgnoreCase))
            {
                return true;
            }
            string host = HostOf(endpoint);
            bool loopback = string.Equals(host, "127.0.0.1", StringComparison.Ordinal) ||
                            string.Equals(host, "localhost", StringComparison.OrdinalIgnoreCase);
            return loopback && PortOf(endpoint) == _port;
        }

        public void Start()
        {
            _running = true;
            LoadChain();

            _listener = new TcpListener(IPAddress.Any, _port);
            _listener.Start();

            _acceptThread = new Thread(AcceptLoop);
            _acceptThread.IsBackground = true;
            _acceptThread.Start();

            _maintenanceThread = new Thread(MaintenanceLoop);
            _maintenanceThread.IsBackground = true;
            _maintenanceThread.Start();

            if (_rpcPort > 0)
            {
                _rpcListener = new TcpListener(IPAddress.Loopback, _rpcPort);
                _rpcListener.Start();
                _rpcThread = new Thread(RpcAcceptLoop);
                _rpcThread.IsBackground = true;
                _rpcThread.Start();
            }

            foreach (string seed in _seeds)
            {
                AddKnown(seed);
            }

            Log("SaveCoins Node gestartet : Port " + _port);
            Log("Node-ID                  : " + _nodeId);
            Log("Kette                    : " + _chain.Count + " Bloecke, Tip " +
                (_chain.Count > 0 ? _chain[_chain.Count - 1].HashHex.Substring(0, 16) + "..." : "-"));
            Log("Seeds                    : " + (_seeds.Count > 0 ? string.Join(", ", _seeds.ToArray()) : "keine"));
            Log("Tor-SOCKS                : " + (_torProxy ?? "deaktiviert"));
            Log("Advertised               : " + SelfEndpoint);
            Log("RPC                      : " + (_rpcPort > 0 ? "127.0.0.1:" + _rpcPort : "deaktiviert"));
        }

        public void Run()
        {
            Console.WriteLine("Kommando 'help' zeigt die verfuegbaren Befehle.");
            while (_running)
            {
                string line = Console.ReadLine();
                if (line == null)
                {
                    break;
                }
                line = line.Trim();
                if (line.Length == 0)
                {
                    continue;
                }
                HandleCommand(line);
            }
            Shutdown();
        }

        private void Shutdown()
        {
            _running = false;
            try { _listener.Stop(); } catch { }
            if (_rpcListener != null)
            {
                try { _rpcListener.Stop(); } catch { }
            }
            Log("Node wird beendet.");
        }

        private static void Log(string text)
        {
            lock (ConsoleLock)
            {
                Console.WriteLine("[" + DateTime.Now.ToString("HH:mm:ss") + "] " + text);
            }
        }

        private void HandleCommand(string line)
        {
            string[] parts = line.Split(new char[] { ' ' }, StringSplitOptions.RemoveEmptyEntries);
            string command = parts[0].ToLowerInvariant();

            if (command == "help")
            {
                Console.WriteLine("status                - Knotenstatus");
                Console.WriteLine("chain                 - alle Bloecke anzeigen");
                Console.WriteLine("peers                 - verbundene und bekannte Peers");
                Console.WriteLine("connect <host:port>   - Peer hinzufuegen und verbinden");
                Console.WriteLine("mine [--message text] [--difficulty n] - Block minen und gossipsen");
                Console.WriteLine("wait <sekunden>       - Pause (fuer Skripte)");
                Console.WriteLine("quit                  - Node beenden");
                return;
            }

            if (command == "status")
            {
                lock (_sync)
                {
                    Console.WriteLine("Port    : " + _port);
                    Console.WriteLine("Hoehe   : " + (_chain.Count - 1));
                    Console.WriteLine("Tip     : " + (_chain.Count > 0 ? _chain[_chain.Count - 1].HashHex : "-"));
                }
                Console.WriteLine("Peers   : " + _peers.Count);
                return;
            }

            if (command == "chain")
            {
                lock (_sync)
                {
                    foreach (BlockRecord block in _chain)
                    {
                        Console.WriteLine("#" + block.Height + "  diff=" + block.Difficulty +
                                          "  nonce=" + block.Nonce + "  " + block.HashHex);
                    }
                }
                return;
            }

            if (command == "peers")
            {
                lock (_peerLock)
                {
                    Console.WriteLine("Verbunden (" + _peers.Count + "):");
                    foreach (Peer peer in _peers.Values)
                    {
                        Console.WriteLine("  " + peer.Endpoint);
                    }
                }
                lock (_knownLock)
                {
                    Console.WriteLine("Bekannt (" + _known.Count + "):");
                    foreach (string endpoint in _known)
                    {
                        Console.WriteLine("  " + endpoint);
                    }
                }
                return;
            }

            if (command == "connect" && parts.Length >= 2)
            {
                AddKnown(parts[1]);
                ConnectTo(parts[1]);
                return;
            }

            if (command == "mine")
            {
                string message = "SaveCoins Node Block";
                int difficulty = 0;
                for (int i = 1; i < parts.Length - 1; i++)
                {
                    if (parts[i] == "--message") message = parts[i + 1];
                    if (parts[i] == "--difficulty") int.TryParse(parts[i + 1], out difficulty);
                }
                Mine(message, difficulty);
                return;
            }

            if (command == "wait" && parts.Length >= 2)
            {
                int seconds;
                if (int.TryParse(parts[1], out seconds) && seconds >= 0 && seconds <= 86400)
                {
                    Thread.Sleep(seconds * 1000);
                }
                return;
            }

            if (command == "quit")
            {
                _running = false;
                return;
            }

            Console.WriteLine("Unbekanntes Kommando: " + command);
        }

        private void Mine(string message, int requestedDifficulty)
        {
            BlockHeader template = new BlockHeader();
            template.Version = 1;
            int difficulty = requestedDifficulty;
            lock (_sync)
            {
                if (_chain.Count > 0)
                {
                    BlockRecord tip = _chain[_chain.Count - 1];
                    Buffer.BlockCopy(tip.Hash, 0, template.PreviousHash, 0, 64);
                    if (difficulty <= 0) difficulty = tip.Difficulty;
                }
            }
            if (difficulty <= 0) difficulty = 18;

            template.MerkleRoot = Crypto.Sha512(Encoding.UTF8.GetBytes(message));
            template.Timestamp = (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
            template.DifficultyBits = difficulty;

            Log("Mine Block mit Difficulty " + difficulty + " ...");
            MineResult result = Miner.Mine(template, difficulty,
                delegate { return !_running; },
                delegate(MineProgress progress)
                {
                    if ((progress.Hashes % 65536) == 0)
                    {
                        Log("  " + progress.Hashes.ToString("N0") + " Hashes, " +
                            progress.HashRate.ToString("N0") + " H/s");
                    }
                });

            if (result == null)
            {
                Log("Mining abgebrochen.");
                return;
            }

            AcceptBlock(Crypto.ToHex(result.HeaderBytes), Crypto.ToHex(result.Hash),
                null, true, true);
        }

        private void AcceptLoop()
        {
            while (_running)
            {
                try
                {
                    TcpClient client = _listener.AcceptTcpClient();
                    // Eindeutiger Schluessel pro Verbindung - sonst verdruengt
                    // der zweite eingehende Peer den ersten ("inbound"-Kollision).
                    string remote = client.Client.RemoteEndPoint.ToString();
                    Thread handler = new Thread(delegate() { HandleClient(client, remote, false); });
                    handler.IsBackground = true;
                    handler.Start();
                }
                catch (SocketException)
                {
                    if (!_running) break;
                }
                catch (Exception ex)
                {
                    Log("Accept-Fehler: " + ex.Message);
                    break;
                }
            }
        }

        private void RpcAcceptLoop()
        {
            while (_running)
            {
                try
                {
                    TcpClient client = _rpcListener.AcceptTcpClient();
                    Thread handler = new Thread(delegate() { HandleRpcClient(client); });
                    handler.IsBackground = true;
                    handler.Start();
                }
                catch (SocketException)
                {
                    if (!_running) break;
                }
                catch
                {
                    if (!_running) break;
                }
            }
        }

        private void HandleRpcClient(TcpClient client)
        {
            try
            {
                using (NetworkStream stream = client.GetStream())
                using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
                using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
                {
                    writer.AutoFlush = true;
                    string line;
                    while (_running && (line = reader.ReadLine()) != null)
                    {
                        string[] parts = line.Split('|');
                        if (parts[0] == "STATUS")
                        {
                            lock (_sync)
                            {
                                writer.WriteLine("STATUS|" + (_chain.Count - 1) + "|" +
                                    (_chain.Count > 0 ? _chain[_chain.Count - 1].HashHex : "-") +
                                    "|" + _peers.Count + "|" + _mempool.Count);
                            }
                        }
                        else if (parts[0] == "TIP")
                        {
                            lock (_sync)
                            {
                                BlockRecord tip = _chain.Count > 0
                                    ? _chain[_chain.Count - 1] : null;
                                writer.WriteLine("TIP|" + (tip == null ? -1 : tip.Height) + "|" +
                                    (tip == null ? "-" : tip.HashHex) + "|" +
                                    (tip == null ? 18 : tip.Difficulty));
                            }
                        }
                        else if (parts[0] == "CHAIN")
                        {
                            lock (_sync)
                            {
                                foreach (BlockRecord block in _chain)
                                {
                                    writer.WriteLine("BLOCK|" + block.Height + "|" +
                                        block.HashHex + "|" + block.HeaderHex + "|" +
                                        (block.Coinbase ?? ""));
                                }
                            }
                            writer.WriteLine("END");
                        }
                        else if (parts[0] == "SUBMIT" && parts.Length >= 3)
                        {
                            string coinbase = parts.Length >= 4 ? parts[3] : "";
                            bool ok = AcceptBlock(parts[1], parts[2], null, true, true, coinbase);
                            string hash = "";
                            try
                            {
                                hash = Crypto.ToHex(Crypto.DoubleSha512(Crypto.FromHex(parts[1])))
                                    .Substring(0, 16);
                            }
                            catch { }
                            writer.WriteLine(ok ? "OK|" + hash : "ERR|block rejected");
                        }
                        else if (parts[0] == "MEMPOOL")
                        {
                            lock (_mempoolLock)
                            {
                                foreach (string transaction in _mempool)
                                {
                                    writer.WriteLine("TX|" + transaction);
                                }
                            }
                            writer.WriteLine("END");
                        }
                        else if (parts[0] == "TX" && parts.Length >= 2)
                        {
                            AddTransaction(parts[1], null);
                            writer.WriteLine("OK|" + Crypto.ToHex(Crypto.Sha512(
                                Encoding.UTF8.GetBytes(parts[1]))).Substring(0, 32));
                        }
                        else
                        {
                            writer.WriteLine("ERR|unknown command");
                        }
                    }
                }
            }
            catch (Exception ex)
            {
                Log("RPC-Fehler: " + ex.Message);
            }
            finally
            {
                try { client.Close(); } catch { }
            }
        }

        private void MaintenanceLoop()
        {
            while (_running)
            {
                Thread.Sleep(5000);
                if (!_running) break;

                List<string> endpoints;
                lock (_knownLock)
                {
                    endpoints = new List<string>(_known);
                }
                foreach (string endpoint in endpoints)
                {
                    if (!_running) break;
                    bool connected;
                    lock (_peerLock)
                    {
                        connected = _peers.ContainsKey(endpoint);
                    }
                    if (!connected)
                    {
                        ConnectTo(endpoint);
                    }
                }

                List<Peer> snapshot;
                lock (_peerLock)
                {
                    snapshot = new List<Peer>(_peers.Values);
                }
                foreach (Peer peer in snapshot)
                {
                    Send(peer, "PING");
                }
            }
        }

        private void AddKnown(string endpoint)
        {
            string normalised = Normalise(endpoint);
            if (normalised.Length == 0 || IsSelf(normalised))
            {
                return;
            }
            lock (_knownLock)
            {
                _known.Add(normalised);
            }
        }

        private static string Normalise(string endpoint)
        {
            if (string.IsNullOrEmpty(endpoint))
            {
                return "";
            }
            string value = endpoint.Trim();
            int colon = value.LastIndexOf(':');
            if (colon <= 0 || colon == value.Length - 1)
            {
                return "";
            }
            int port;
            if (!int.TryParse(value.Substring(colon + 1), out port) || port < 1 || port > 65535)
            {
                return "";
            }
            return value;
        }

        private static string HostOf(string endpoint)
        {
            int colon = endpoint.LastIndexOf(':');
            return colon > 0 ? endpoint.Substring(0, colon) : endpoint;
        }

        private static int PortOf(string endpoint)
        {
            int colon = endpoint.LastIndexOf(':');
            int port;
            if (colon > 0 && int.TryParse(endpoint.Substring(colon + 1), out port))
            {
                return port;
            }
            return 0;
        }

        private void ConnectTo(string endpoint)
        {
            string normalised = Normalise(endpoint);
            if (normalised.Length == 0 || IsSelf(normalised))
            {
                return;
            }

            string host = HostOf(normalised);
            bool onion = host.EndsWith(".onion", StringComparison.OrdinalIgnoreCase);
            if (onion && _torProxy == null)
            {
                Log("Peer " + normalised + " ist eine .onion-Adresse, aber --tor ist nicht gesetzt.");
                return;
            }
            bool viaTor = _torProxy != null;

            lock (_peerLock)
            {
                if (_peers.ContainsKey(normalised))
                {
                    return;
                }
            }

            Thread thread = new Thread(delegate()
            {
                TcpClient client = null;
                try
                {
                    int port = PortOf(normalised);
                    if (viaTor)
                    {
                        int proxyPort = 9050;
                        string proxyHost = HostOf(_torProxy);
                        int.TryParse(_torProxy.Substring(_torProxy.LastIndexOf(':') + 1),
                            out proxyPort);
                        client = Socks5.Connect(host, port, proxyHost, proxyPort);
                    }
                    else
                    {
                        client = new TcpClient();
                        IAsyncResult result = client.BeginConnect(host, port, null, null);
                        if (!result.AsyncWaitHandle.WaitOne(2000, false))
                        {
                            client.Close();
                            return;
                        }
                        client.EndConnect(result);
                    }
                    HandleClient(client, normalised, true);
                }
                catch (Exception ex)
                {
                    Log("Verbindung zu " + normalised + " fehlgeschlagen: " + ex.Message);
                    if (client != null)
                    {
                        try { client.Close(); } catch { }
                    }
                }
            });
            thread.IsBackground = true;
            thread.Start();
        }

        private void HandleClient(TcpClient client, string endpoint, bool outbound)
        {
            Peer peer = new Peer();
            peer.Client = client;
            peer.Endpoint = endpoint;
            peer.Alive = true;

            try
            {
                peer.Stream = client.GetStream();
                peer.Reader = new StreamReader(peer.Stream, new UTF8Encoding(false));
                peer.Writer = new StreamWriter(peer.Stream, new UTF8Encoding(false));
                peer.Writer.AutoFlush = true;
            }
            catch
            {
                client.Close();
                return;
            }

            lock (_peerLock)
            {
                if (_peers.ContainsKey(endpoint))
                {
                    client.Close();
                    return;
                }
                _peers[endpoint] = peer;
            }

            Log("Verbunden: " + endpoint + (outbound ? " (outbound)" : " (inbound)"));

            try
            {
                Send(peer, "HELLO|1|" + SelfEndpoint + "|" + _nodeId);
                SendPeerList(peer);
                SendHaves(peer);

                while (_running && peer.Alive)
                {
                    string line = peer.Reader.ReadLine();
                    if (line == null)
                    {
                        break;
                    }
                    Dispatch(peer, line);
                }
            }
            catch (Exception ex)
            {
                Log("Verbindung " + endpoint + " getrennt: " + ex.Message);
            }
            finally
            {
                peer.Alive = false;
                lock (_peerLock)
                {
                    _peers.Remove(endpoint);
                }
                try { client.Close(); } catch { }
                Log("Getrennt: " + endpoint);
            }
        }

        private void Dispatch(Peer peer, string line)
        {
            string[] parts = line.Split('|');
            if (parts.Length == 0) return;

            if (parts[0] == "HELLO")
            {
                if (parts.Length >= 3)
                {
                    int legacyPort;
                    if (int.TryParse(parts[2], out legacyPort))
                    {
                        if (legacyPort > 0)
                        {
                            AddKnown(HostOf(peer.Endpoint) + ":" + legacyPort);
                        }
                    }
                    else
                    {
                        AddKnown(parts[2]);
                    }
                }
                return;
            }

            if (parts[0] == "PEERS")
            {
                for (int i = 1; i < parts.Length; i++)
                {
                    AddKnown(parts[i]);
                }
                return;
            }

            if (parts[0] == "PING")
            {
                Send(peer, "PONG");
                return;
            }

            if (parts[0] == "HAVE")
            {
                int height;
                if (parts.Length >= 2 && int.TryParse(parts[1], out height))
                {
                    lock (_sync)
                    {
                        if (height > _chain.Count - 1)
                        {
                            Send(peer, "REQUEST|" + _chain.Count);
                        }
                    }
                }
                return;
            }

            if (parts[0] == "REQUEST")
            {
                int height;
                if (parts.Length >= 2 && int.TryParse(parts[1], out height))
                {
                    lock (_sync)
                    {
                        if (height >= 0 && height < _chain.Count)
                        {
                            Send(peer, "PIECE|" + height + "|" +
                                Crypto.ToHex(_chain[height].Header) + "|" + _chain[height].HashHex +
                                "|" + (_chain[height].Coinbase ?? ""));
                        }
                    }
                }
                return;
            }

            if (parts[0] == "PIECE")
            {
                if (parts.Length >= 4)
                {
                    string coinbase = parts.Length >= 5 ? parts[4] : "";
                    AcceptBlock(parts[2], parts[3], peer, true, false, coinbase);
                }
                return;
            }

            if (parts[0] == "BLOCK")
            {
                if (parts.Length >= 3)
                {
                    string coinbase = parts.Length >= 4 ? parts[3] : "";
                    AcceptBlock(parts[1], parts[2], peer, true, true, coinbase);
                }
                return;
            }

            if (parts[0] == "TX")
            {
                if (parts.Length >= 2)
                {
                    AddTransaction(parts[1], peer);
                }
                return;
            }
        }

        private void AddTransaction(string payload, Peer source)
        {
            string hash = Crypto.ToHex(Crypto.Sha512(Encoding.UTF8.GetBytes(payload)));
            bool added;
            lock (_mempoolLock)
            {
                added = _mempool.Add(hash);
            }
            if (!added)
            {
                return;
            }
            Log("TX im Mempool: " + hash.Substring(0, 16) + "...");
            Broadcast("TX|" + payload, source);
        }

        private void Send(Peer peer, string line)
        {
            if (peer == null || !peer.Alive || peer.Writer == null)
            {
                return;
            }
            lock (peer.SendLock)
            {
                try
                {
                    peer.Writer.WriteLine(line);
                    peer.Writer.Flush();
                }
                catch
                {
                    peer.Alive = false;
                }
            }
        }

        private void Broadcast(string line, Peer exclude)
        {
            List<Peer> snapshot;
            lock (_peerLock)
            {
                snapshot = new List<Peer>(_peers.Values);
            }
            foreach (Peer peer in snapshot)
            {
                if (peer != exclude)
                {
                    Send(peer, line);
                }
            }
        }

        private void SendPeerList(Peer peer)
        {
            string[] endpoints;
            lock (_knownLock)
            {
                endpoints = new string[_known.Count];
                _known.CopyTo(endpoints);
            }
            string line = "PEERS";
            for (int i = 0; i < endpoints.Length; i++)
            {
                line += "|" + endpoints[i];
            }
            Send(peer, line);
        }

        private void SendHaves(Peer peer)
        {
            lock (_sync)
            {
                foreach (BlockRecord block in _chain)
                {
                    Send(peer, "HAVE|" + block.Height + "|" + block.HashHex);
                }
            }
        }

        private bool AcceptBlock(string headerHex, string hashHex, Peer source,
            bool persist, bool gossip, string coinbase = "")
        {
            byte[] header;
            byte[] hash;
            try
            {
                header = Crypto.FromHex(headerHex);
                hash = string.IsNullOrEmpty(hashHex) ? null : Crypto.FromHex(hashHex);
            }
            catch
            {
                return false;
            }

            if (header == null || header.Length != 152)
            {
                return false;
            }

            byte[] computed = Crypto.DoubleSha512(header);
            if (hash != null && !string.Equals(Crypto.ToHex(computed), Crypto.ToHex(hash),
                    StringComparison.OrdinalIgnoreCase))
            {
                return false;
            }
            hash = computed;

            BlockHeader parsed;
            try
            {
                parsed = BlockHeader.FromBytes(header);
            }
            catch
            {
                return false;
            }

            if (parsed.Version != 1 || parsed.DifficultyBits < 1 || parsed.DifficultyBits > 64 ||
                Crypto.CountLeadingZeroBits(hash) < parsed.DifficultyBits)
            {
                return false;
            }

            // Coinbase-Adresse ist im MerkleRoot gebunden - der Miner kann nicht
            // nachträglich eine fremde Adresse in den Reward schmuggeln.
            if (!string.IsNullOrEmpty(coinbase) &&
                !string.Equals(Crypto.ToHex(parsed.MerkleRoot),
                    Crypto.ToHex(Crypto.CoinbaseRoot(coinbase)),
                    StringComparison.OrdinalIgnoreCase))
            {
                Log("Block abgelehnt: Coinbase passt nicht zum MerkleRoot.");
                return false;
            }

            bool added = false;
            int height = -1;
            lock (_sync)
            {
                if (_chain.Count == 0)
                {
                    if (string.Equals(Crypto.ToHex(hash), Genesis.HashHex,
                            StringComparison.OrdinalIgnoreCase))
                    {
                        _chain.Add(MakeRecord(0, header, hash, coinbase));
                        added = true;
                        height = 0;
                    }
                }
                else
                {
                    BlockRecord tip = _chain[_chain.Count - 1];
                    if (string.Equals(Crypto.ToHex(parsed.PreviousHash), tip.HashHex,
                            StringComparison.OrdinalIgnoreCase))
                    {
                        height = tip.Height + 1;
                        _chain.Add(MakeRecord(height, header, hash, coinbase));
                        added = true;
                    }
                }
            }

            if (!added)
            {
                return false;
            }

            if (persist)
            {
                SaveChain();
            }

            Log("Block #" + height + " akzeptiert: " + Crypto.ToHex(hash).Substring(0, 16) + "...");
            Broadcast("HAVE|" + height + "|" + Crypto.ToHex(hash), null);
            if (gossip)
            {
                Broadcast("BLOCK|" + Crypto.ToHex(header) + "|" + Crypto.ToHex(hash) +
                          (string.IsNullOrEmpty(coinbase) ? "" : "|" + coinbase), source);
            }
            return true;
        }

        private static BlockRecord MakeRecord(int height, byte[] header, byte[] hash,
            string coinbase = "")
        {
            BlockHeader parsed = BlockHeader.FromBytes(header);
            BlockRecord record = new BlockRecord();
            record.Height = height;
            record.Header = header;
            record.Hash = hash;
            record.HeaderHex = Crypto.ToHex(header);
            record.HashHex = Crypto.ToHex(hash);
            record.Difficulty = parsed.DifficultyBits;
            record.Nonce = parsed.Nonce;
            record.Timestamp = parsed.Timestamp;
            record.Coinbase = coinbase ?? "";
            return record;
        }

        private void LoadChain()
        {
            if (!File.Exists(_chainPath))
            {
                AcceptBlock(Genesis.HeaderHex, Genesis.HashHex, null, true, false);
                return;
            }

            string[] lines = File.ReadAllLines(_chainPath);
            foreach (string raw in lines)
            {
                string line = raw.Trim();
                if (line.Length == 0 || line.StartsWith("#")) continue;
                string[] parts = line.Split('|');
                if (parts.Length >= 3)
                {
                    string coinbase = parts.Length >= 4 ? parts[3] : "";
                    AcceptBlock(parts[2], parts[1], null, false, false, coinbase);
                }
            }

            if (_chain.Count == 0)
            {
                AcceptBlock(Genesis.HeaderHex, Genesis.HashHex, null, true, false);
            }
        }

        private void SaveChain()
        {
            List<string> lines = new List<string>();
            lines.Add("# SaveCoins Chain - height|hash|header|coinbase");
            lock (_sync)
            {
                foreach (BlockRecord block in _chain)
                {
                    lines.Add(block.Height + "|" + block.HashHex + "|" + block.HeaderHex +
                              "|" + (block.Coinbase ?? ""));
                }
            }
            string temporary = _chainPath + ".tmp";
            File.WriteAllLines(temporary, lines.ToArray());
            if (File.Exists(_chainPath))
            {
                File.Delete(_chainPath);
            }
            File.Move(temporary, _chainPath);
        }
    }
}

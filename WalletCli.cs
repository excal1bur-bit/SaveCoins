using System;
using System.Collections.Generic;
using System.IO;
using System.Net.Sockets;
using System.Text;
using SaveCoins.Core;

namespace SaveCoins.WalletCli
{
    /// <summary>
    /// Post-quantum Wallet-Prototyp: Lamport One-Time Signatures in einem
    /// SHA-512-Merkle-Baum (XMSS-artig, zustandsbehaftet).
    ///
    /// WICHTIG: Lehrimplementation, nicht auditiert, nicht FIPS 205 (SPHINCS+).
    /// Jeder Blattindex darf nur EINMAL signiert werden.
    /// </summary>
    internal static class Program
    {
        private const int TreeHeight = 4;
        private const int LeafCount = 1 << TreeHeight;
        private const int HashSize = 64;
        private const int LamportBits = 256;
        private const string KeyType = "pq-merkle-lamport-v1";
        private const string SigType = "savecoins-pq-sig-v1";

        private static string BaseDirectory
        {
            get { return AppDomain.CurrentDomain.BaseDirectory; }
        }

        private static string WalletDirectory
        {
            get { return Path.Combine(BaseDirectory, "wallet"); }
        }

        private static string SignatureDirectory
        {
            get { return Path.Combine(BaseDirectory, "signatures"); }
        }

        private static string LedgerPath
        {
            get { return Path.Combine(BaseDirectory, "ledger.txt"); }
        }

        private static string HistoryPath
        {
            get { return Path.Combine(BaseDirectory, "history.txt"); }
        }

        private static int Main(string[] args)
        {
            try
            {
                if (args == null || args.Length == 0)
                {
                    PrintHelp();
                    return 1;
                }

                string command = args[0].ToLowerInvariant();
                if (command == "new") return NewWallet(args);
                if (command == "list") return ListWallets();
                if (command == "show") return ShowWallet(args);
                if (command == "address") return PrintAddress(args);
                if (command == "balance") return PrintBalance(args);
                if (command == "credit") return Credit(args);
                if (command == "transfer") return Transfer(args);
                if (command == "sign") return Sign(args);
                if (command == "verify") return VerifySignature(args);
                if (command == "tx") return CreateTransaction(args);
                if (command == "broadcast") return BroadcastTransaction(args);
                if (command == "sync") return SyncNode(args);
                if (command == "claim") return ClaimRewards(args);
                if (command == "help") { PrintHelp(); return 0; }

                PrintHelp();
                return 1;
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine("Fehler: " + ex.Message);
                return 1;
            }
        }

        private static string Arg(string[] args, string name, string fallback)
        {
            for (int i = 1; i < args.Length; i++)
            {
                if (string.Equals(args[i], name, StringComparison.OrdinalIgnoreCase) &&
                    i + 1 < args.Length)
                {
                    return args[i + 1];
                }
            }
            return fallback;
        }

        private static bool HasFlag(string[] args, string flag)
        {
            for (int i = 1; i < args.Length; i++)
            {
                if (string.Equals(args[i], flag, StringComparison.OrdinalIgnoreCase))
                {
                    return true;
                }
            }
            return false;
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

        /// <summary>
        /// Verbindet zum Node - direkt oder über Tor SOCKS5. Bei .onion-Zielen
        /// wird ohne explizites --tor automatisch 127.0.0.1:9050 verwendet.
        /// </summary>
        private static TcpClient ConnectRemote(string endpoint, string[] args)
        {
            if (string.IsNullOrEmpty(endpoint))
            {
                throw new ArgumentException("--node wird benötigt.");
            }
            string host = HostOf(endpoint);
            int port = PortOf(endpoint);
            if (port < 1 || port > 65535)
            {
                throw new ArgumentException("Ungueltiger Node-Endpoint.");
            }

            string proxy = Arg(args, "--tor", "");
            bool onion = host.EndsWith(".onion", StringComparison.OrdinalIgnoreCase);
            if (proxy.Length == 0 && !onion)
            {
                TcpClient direct = new TcpClient();
                direct.Connect(host, port);
                return direct;
            }
            if (proxy.Length == 0)
            {
                proxy = "127.0.0.1:9050";
            }

            int proxyPort;
            if (!int.TryParse(proxy.Substring(proxy.LastIndexOf(':') + 1), out proxyPort))
            {
                proxyPort = 9050;
            }
            return Socks5.Connect(host, port, HostOf(proxy), proxyPort);
        }

        private static void EnsureDirectories()
        {
            if (!Directory.Exists(WalletDirectory))
            {
                Directory.CreateDirectory(WalletDirectory);
            }
            if (!Directory.Exists(SignatureDirectory))
            {
                Directory.CreateDirectory(SignatureDirectory);
            }
        }

        private static string KeyPath(string name)
        {
            return Path.Combine(WalletDirectory, name + ".pqkey");
        }

        private static Dictionary<string, string> ReadMap(string path)
        {
            Dictionary<string, string> result = new Dictionary<string, string>();
            foreach (string raw in File.ReadAllLines(path))
            {
                string line = raw.Trim();
                if (line.Length == 0 || line.StartsWith("#"))
                {
                    continue;
                }
                int index = line.IndexOf('=');
                if (index > 0)
                {
                    result[line.Substring(0, index)] = line.Substring(index + 1);
                }
            }
            return result;
        }

        private static void WriteInt32LE(byte[] target, int offset, int value)
        {
            for (int i = 0; i < 4; i++)
            {
                target[offset + i] = (byte)(value >> (8 * i));
            }
        }

        private static void WriteInt16LE(byte[] target, int offset, int value)
        {
            for (int i = 0; i < 2; i++)
            {
                target[offset + i] = (byte)(value >> (8 * i));
            }
        }

        private static byte[] Concat(params byte[][] arrays)
        {
            int length = 0;
            for (int i = 0; i < arrays.Length; i++)
            {
                length += arrays[i].Length;
            }
            byte[] result = new byte[length];
            int offset = 0;
            for (int i = 0; i < arrays.Length; i++)
            {
                Buffer.BlockCopy(arrays[i], 0, result, offset, arrays[i].Length);
                offset += arrays[i].Length;
            }
            return result;
        }

        /// <summary>
        /// Deterministisch aus dem Seed abgeleiteter Lamport-Geheimwert.
        /// </summary>
        private static byte[] Secret(byte[] seed, int index, int bit, int choice)
        {
            byte[] input = new byte[32 + 1 + 4 + 2 + 1];
            Buffer.BlockCopy(seed, 0, input, 0, 32);
            input[32] = (byte)'L';
            WriteInt32LE(input, 33, index);
            WriteInt16LE(input, 37, (short)bit);
            input[39] = (byte)choice;
            return Crypto.Sha512(input);
        }

        private static byte[] LamportPublicKey(byte[] seed, int index)
        {
            byte[] publicKey = new byte[LamportBits * 2 * HashSize];
            for (int bit = 0; bit < LamportBits; bit++)
            {
                byte[] hash0 = Crypto.Sha512(Secret(seed, index, bit, 0));
                byte[] hash1 = Crypto.Sha512(Secret(seed, index, bit, 1));
                int offset = bit * 2 * HashSize;
                Buffer.BlockCopy(hash0, 0, publicKey, offset, HashSize);
                Buffer.BlockCopy(hash1, 0, publicKey, offset + HashSize, HashSize);
            }
            return publicKey;
        }

        /// <summary>
        /// levels[0] = Blätter, levels[height] = Wurzel.
        /// </summary>
        private static byte[][][] BuildTree(byte[] seed)
        {
            byte[][] leaves = new byte[LeafCount][];
            for (int i = 0; i < LeafCount; i++)
            {
                leaves[i] = Crypto.Sha512(LamportPublicKey(seed, i));
            }

            List<byte[][]> levels = new List<byte[][]>();
            byte[][] current = leaves;
            levels.Add(current);
            while (current.Length > 1)
            {
                byte[][] next = new byte[current.Length / 2][];
                for (int i = 0; i < next.Length; i++)
                {
                    next[i] = Crypto.Sha512(Concat(current[2 * i], current[2 * i + 1]));
                }
                levels.Add(next);
                current = next;
            }
            return levels.ToArray();
        }

        private static byte[] AuthenticationPath(byte[][][] levels, int index)
        {
            List<byte[]> path = new List<byte[]>();
            int position = index;
            for (int level = 0; level < TreeHeight; level++)
            {
                path.Add(levels[level][position ^ 1]);
                position >>= 1;
            }
            return Concat(path.ToArray());
        }

        private static byte[] RootFromPath(byte[] leaf, byte[] path, int index)
        {
            byte[] node = leaf;
            int position = index;
            for (int level = 0; level < TreeHeight; level++)
            {
                byte[] sibling = new byte[HashSize];
                Buffer.BlockCopy(path, level * HashSize, sibling, 0, HashSize);
                byte[] combined = (position & 1) == 0
                    ? Concat(node, sibling)
                    : Concat(sibling, node);
                node = Crypto.Sha512(combined);
                position >>= 1;
            }
            return node;
        }

        private static byte[] MessageBits(string message)
        {
            byte[] digest = Crypto.Sha512(Encoding.UTF8.GetBytes(message));
            byte[] bits = new byte[LamportBits];
            for (int bit = 0; bit < LamportBits; bit++)
            {
                bits[bit] = (byte)((digest[bit / 8] >> (7 - (bit % 8))) & 1);
            }
            return bits;
        }

        private static string AddressFromRoot(byte[] root)
        {
            byte[] payload = new byte[20];
            Buffer.BlockCopy(root, 0, payload, 0, 20);
            return "S" + Crypto.Base58Check(0x00, payload);
        }

        private sealed class KeyData
        {
            public string Name;
            public string Path;
            public byte[] Seed;
            public int Index;
            public byte[] Root;
            public string Address;
        }

        private static KeyData LoadKey(string name)
        {
            string path = KeyPath(name);
            if (!File.Exists(path))
            {
                throw new FileNotFoundException("Wallet \"" + name + "\" existiert nicht: " + path);
            }
            Dictionary<string, string> map = ReadMap(path);
            if (!map.ContainsKey("type") || map["type"] != KeyType)
            {
                throw new InvalidDataException("Unbekanntes Key-Format (Post-Quantum Wallet erwartet).");
            }

            KeyData key = new KeyData();
            key.Name = name;
            key.Path = path;
            key.Seed = Crypto.FromHex(map["seed"]);
            key.Index = int.Parse(map["index"]);
            key.Root = Crypto.FromHex(map["root"]);
            key.Address = map["address"];
            if (key.Seed.Length != 32 || key.Root.Length != HashSize ||
                key.Index < 0 || key.Index >= LeafCount)
            {
                throw new InvalidDataException("Ungueltiger Key-Inhalt.");
            }
            return key;
        }

        private static int NewWallet(string[] args)
        {
            string name = Arg(args, "--name", "patri");
            if (name.Length == 0 || name.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
            {
                throw new ArgumentException("Ungueltiger Wallet-Name.");
            }

            EnsureDirectories();
            string path = KeyPath(name);
            if (File.Exists(path))
            {
                throw new InvalidOperationException("Wallet \"" + name + "\" existiert bereits.");
            }

            byte[] seed = new byte[32];
            using (System.Security.Cryptography.RNGCryptoServiceProvider rng =
                new System.Security.Cryptography.RNGCryptoServiceProvider())
            {
                rng.GetBytes(seed);
            }

            byte[][][] levels = BuildTree(seed);
            byte[] root = levels[TreeHeight][0];
            string address = AddressFromRoot(root);

            List<string> lines = new List<string>();
            lines.Add("# SaveCoins Post-Quantum Demo-Wallet - Seed im Klartext, nicht fuer Produktion");
            lines.Add("type=" + KeyType);
            lines.Add("height=" + TreeHeight);
            lines.Add("seed=" + Crypto.ToHex(seed));
            lines.Add("index=0");
            lines.Add("root=" + Crypto.ToHex(root));
            lines.Add("address=" + address);
            File.WriteAllLines(path, lines.ToArray());

            Console.WriteLine("Post-Quantum Wallet erstellt : " + name);
            Console.WriteLine("Verfahren                    : Lamport-OTS in SHA-512-Merkle-Baum (Hoehe " + TreeHeight + ")");
            Console.WriteLine("Adresse                      : " + address);
            Console.WriteLine("Signatur-Kapazitaet          : " + LeafCount + " (jeder Index nur 1x nutzbar)");
            Console.WriteLine("Datei                        : " + path);
            return 0;
        }

        private static int ListWallets()
        {
            EnsureDirectories();
            string[] files = Directory.GetFiles(WalletDirectory, "*.pqkey");
            Console.WriteLine("Post-Quantum Wallets (" + files.Length + "):");
            foreach (string file in files)
            {
                Dictionary<string, string> map = ReadMap(file);
                Console.WriteLine("  " + Path.GetFileNameWithoutExtension(file) + "  " +
                    (map.ContainsKey("address") ? map["address"] : "(keine Adresse)"));
            }
            return 0;
        }

        private static int ShowWallet(string[] args)
        {
            KeyData key = LoadKey(Arg(args, "--name", "patri"));
            Console.WriteLine("Wallet          : " + key.Name);
            Console.WriteLine("Verfahren       : " + KeyType);
            Console.WriteLine("Adresse         : " + key.Address);
            Console.WriteLine("Merkle Root     : " + Crypto.ToHex(key.Root));
            Console.WriteLine("Naechster Index : " + key.Index + " von " + LeafCount);
            if (HasFlag(args, "--private"))
            {
                Console.WriteLine("Seed            : " + Crypto.ToHex(key.Seed));
            }
            return 0;
        }

        private static int PrintAddress(string[] args)
        {
            Console.WriteLine(LoadKey(Arg(args, "--name", "patri")).Address);
            return 0;
        }

        private static string ResolveAddress(string value)
        {
            if (value.StartsWith("S", StringComparison.Ordinal))
            {
                return value;
            }
            return LoadKey(value).Address;
        }

        private sealed class Utxo
        {
            public string TxId;
            public string Address;
            public long Amount;
            public long Time;
        }

        private static List<Utxo> LoadUtxos()
        {
            List<Utxo> result = new List<Utxo>();
            if (!File.Exists(LedgerPath))
            {
                return result;
            }
            foreach (string raw in File.ReadAllLines(LedgerPath))
            {
                string line = raw.Trim();
                if (line.Length == 0 || line.StartsWith("#"))
                {
                    continue;
                }
                string[] parts = line.Split('|');
                if (parts.Length != 4)
                {
                    continue;
                }
                Utxo utxo = new Utxo();
                utxo.TxId = parts[0];
                utxo.Address = parts[1];
                long amount;
                long time;
                long.TryParse(parts[2], out amount);
                long.TryParse(parts[3], out time);
                utxo.Amount = amount;
                utxo.Time = time;
                result.Add(utxo);
            }
            return result;
        }

        private static void SaveUtxos(List<Utxo> utxos)
        {
            List<string> lines = new List<string>();
            lines.Add("# SaveCoins Demo-Ledger - keine echte Blockchain");
            foreach (Utxo utxo in utxos)
            {
                lines.Add(utxo.TxId + "|" + utxo.Address + "|" + utxo.Amount + "|" + utxo.Time);
            }
            File.WriteAllLines(LedgerPath, lines.ToArray());
        }

        private static void AppendHistory(string line)
        {
            File.AppendAllText(HistoryPath,
                DateTime.Now.ToString("HH:mm:ss") + " " + line + Environment.NewLine);
        }

        private static long UnixSeconds()
        {
            return (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
        }

        private static int PrintBalance(string[] args)
        {
            string value = Arg(args, "--address", Arg(args, "--name", "patri"));
            string address = ResolveAddress(value);
            long balance = 0;
            int count = 0;
            foreach (Utxo utxo in LoadUtxos())
            {
                if (string.Equals(utxo.Address, address, StringComparison.Ordinal))
                {
                    balance += utxo.Amount;
                    count++;
                }
            }
            Console.WriteLine("Adresse : " + address);
            Console.WriteLine("Guthaben: " + balance + " SVC (" + count + " UTXOs)");
            return 0;
        }

        private static int Credit(string[] args)
        {
            string address = ResolveAddress(Arg(args, "--address", ""));
            long amount;
            if (!long.TryParse(Arg(args, "--amount", "0"), out amount) || amount <= 0)
            {
                throw new ArgumentException("Ungueltiger Betrag.");
            }
            string txid = Arg(args, "--txid", "faucet-" + Guid.NewGuid().ToString("N"));

            List<Utxo> utxos = LoadUtxos();
            Utxo utxo = new Utxo();
            utxo.TxId = txid;
            utxo.Address = address;
            utxo.Amount = amount;
            utxo.Time = UnixSeconds();
            utxos.Add(utxo);
            SaveUtxos(utxos);

            AppendHistory("CREDIT " + amount + " SVC -> " + address + " (txid " + txid + ")");
            Console.WriteLine("Gutschrift: " + amount + " SVC an " + address);
            Console.WriteLine("TXID      : " + txid);
            return 0;
        }

        private static int Transfer(string[] args)
        {
            KeyData sender = LoadKey(Arg(args, "--from", "patri"));
            string to = Arg(args, "--to", "");
            if (to.Length == 0)
            {
                throw new ArgumentException("--to wird benoetigt.");
            }
            string toAddress = ResolveAddress(to);

            long amount;
            if (!long.TryParse(Arg(args, "--amount", "0"), out amount) || amount <= 0)
            {
                throw new ArgumentException("Ungueltiger Betrag.");
            }

            List<Utxo> utxos = LoadUtxos();
            List<Utxo> mine = new List<Utxo>();
            foreach (Utxo utxo in utxos)
            {
                if (string.Equals(utxo.Address, sender.Address, StringComparison.Ordinal))
                {
                    mine.Add(utxo);
                }
            }
            mine.Sort(delegate(Utxo a, Utxo b) { return b.Amount.CompareTo(a.Amount); });

            long sum = 0;
            List<Utxo> selected = new List<Utxo>();
            foreach (Utxo utxo in mine)
            {
                selected.Add(utxo);
                sum += utxo.Amount;
                if (sum >= amount)
                {
                    break;
                }
            }
            if (sum < amount)
            {
                throw new InvalidOperationException("Unzureichendes Guthaben: " + sum +
                                                    " SVC vorhanden, " + amount + " SVC gewuenscht.");
            }

            long now = UnixSeconds();
            string seedText = sender.Address + toAddress + amount + now + Guid.NewGuid().ToString("N");
            string txid = Crypto.ToHex(Crypto.Sha512(Encoding.UTF8.GetBytes(seedText))).Substring(0, 32);

            foreach (Utxo utxo in selected)
            {
                utxos.Remove(utxo);
            }

            Utxo payment = new Utxo();
            payment.TxId = txid + ":0";
            payment.Address = toAddress;
            payment.Amount = amount;
            payment.Time = now;
            utxos.Add(payment);

            if (sum > amount)
            {
                Utxo change = new Utxo();
                change.TxId = txid + ":1";
                change.Address = sender.Address;
                change.Amount = sum - amount;
                change.Time = now;
                utxos.Add(change);
            }

            SaveUtxos(utxos);
            AppendHistory("TRANSFER " + amount + " SVC " + sender.Address + " -> " + toAddress +
                          " (txid " + txid + ")");

            Console.WriteLine("Ueberweisung  : " + amount + " SVC");
            Console.WriteLine("Von           : " + sender.Address);
            Console.WriteLine("An            : " + toAddress);
            Console.WriteLine("TXID          : " + txid);
            Console.WriteLine("Wechselgeld   : " + (sum - amount) + " SVC");
            return 0;
        }

        private static Dictionary<string, string> BuildSignature(KeyData key, string message)
        {
            byte[][][] tree = BuildTree(key.Seed);
            byte[] path = AuthenticationPath(tree, key.Index);
            byte[] bits = MessageBits(message);
            byte[] signature = new byte[LamportBits * HashSize];
            for (int bit = 0; bit < LamportBits; bit++)
            {
                byte[] secret = Secret(key.Seed, key.Index, bit, bits[bit]);
                Buffer.BlockCopy(secret, 0, signature, bit * HashSize, HashSize);
            }
            byte[] publicKey = LamportPublicKey(key.Seed, key.Index);

            Dictionary<string, string> map = new Dictionary<string, string>();
            map["type"] = SigType;
            map["index"] = key.Index.ToString();
            map["address"] = key.Address;
            map["root"] = Crypto.ToHex(key.Root);
            map["sig"] = Crypto.ToHex(signature);
            map["pk"] = Crypto.ToHex(publicKey);
            map["path"] = Crypto.ToHex(path);
            return map;
        }

        private static void WriteMap(string path, Dictionary<string, string> map)
        {
            List<string> lines = new List<string>();
            foreach (KeyValuePair<string, string> pair in map)
            {
                lines.Add(pair.Key + "=" + pair.Value);
            }
            File.WriteAllLines(path, lines.ToArray());
        }

        private static int Sign(string[] args)
        {
            KeyData key = LoadKey(Arg(args, "--name", "patri"));
            string message = Arg(args, "--message", "");

            Dictionary<string, string> signature = BuildSignature(key, message);
            string file = Path.Combine(SignatureDirectory,
                key.Name + "." + key.Index + ".sig");
            WriteMap(file, signature);

            int used = key.Index;
            UpdateKeyIndex(key.Path, used + 1);

            Console.WriteLine("Signiert mit Index " + used + " von " + LeafCount);
            Console.WriteLine("Signaturdatei: " + file);
            if (used + 1 >= LeafCount)
            {
                Console.WriteLine("WARNUNG: Alle " + LeafCount +
                                  " Einmal-Signaturplaetze sind jetzt aufgebraucht.");
            }
            return 0;
        }

        private static void UpdateKeyIndex(string path, int newIndex)
        {
            string[] lines = File.ReadAllLines(path);
            for (int i = 0; i < lines.Length; i++)
            {
                if (lines[i].StartsWith("index=", StringComparison.Ordinal))
                {
                    lines[i] = "index=" + newIndex;
                }
            }
            File.WriteAllLines(path, lines);
        }

        private static int VerifySignature(string[] args)
        {
            string file = Arg(args, "--file", "");
            if (!File.Exists(file))
            {
                throw new FileNotFoundException("Signaturdatei nicht gefunden: " + file);
            }
            Dictionary<string, string> map = ReadMap(file);
            if (!map.ContainsKey("type") || map["type"] != SigType)
            {
                throw new InvalidDataException("Unbekanntes Signaturformat.");
            }

            string message = Arg(args, "--message", "");
            int index = int.Parse(map["index"]);
            byte[] root = Crypto.FromHex(map["root"]);
            byte[] signature = Crypto.FromHex(map["sig"]);
            byte[] publicKey = Crypto.FromHex(map["pk"]);
            byte[] path = Crypto.FromHex(map["path"]);
            string address = map["address"];

            bool valid = index >= 0 && index < LeafCount &&
                         signature.Length == LamportBits * HashSize &&
                         publicKey.Length == LamportBits * 2 * HashSize &&
                         path.Length == TreeHeight * HashSize &&
                         root.Length == HashSize;

            if (valid)
            {
                byte[] bits = MessageBits(message);
                for (int bit = 0; bit < LamportBits && valid; bit++)
                {
                    byte[] revealed = new byte[HashSize];
                    Buffer.BlockCopy(signature, bit * HashSize, revealed, 0, HashSize);
                    byte[] hashed = Crypto.Sha512(revealed);
                    int offset = bit * 2 * HashSize + bits[bit] * HashSize;
                    for (int i = 0; i < HashSize; i++)
                    {
                        if (hashed[i] != publicKey[offset + i])
                        {
                            valid = false;
                            break;
                        }
                    }
                }
            }

            if (valid)
            {
                byte[] leaf = Crypto.Sha512(publicKey);
                byte[] computedRoot = RootFromPath(leaf, path, index);
                valid = string.Equals(Crypto.ToHex(computedRoot), Crypto.ToHex(root),
                    StringComparison.Ordinal);
            }

            if (valid)
            {
                valid = string.Equals(AddressFromRoot(root), address, StringComparison.Ordinal);
            }

            string required = Arg(args, "--address", "");
            if (valid && required.Length > 0)
            {
                valid = string.Equals(required, address, StringComparison.Ordinal);
            }

            Console.WriteLine("Post-Quantum Signatur gueltig: " + valid);
            Console.WriteLine("Index    : " + index);
            Console.WriteLine("Adresse  : " + address);
            return valid ? 0 : 1;
        }

        private static int CreateTransaction(string[] args)
        {
            KeyData sender = LoadKey(Arg(args, "--from", "patri"));
            string to = Arg(args, "--to", "");
            if (to.Length == 0)
            {
                throw new ArgumentException("--to wird benötigt.");
            }
            string recipient = ResolveAddress(to);
            long amount;
            if (!long.TryParse(Arg(args, "--amount", "0"), out amount) || amount <= 0)
            {
                throw new ArgumentException("Ungueltiger Betrag.");
            }

            List<Utxo> utxos = LoadUtxos();
            List<Utxo> mine = new List<Utxo>();
            foreach (Utxo utxo in utxos)
            {
                if (string.Equals(utxo.Address, sender.Address, StringComparison.Ordinal))
                {
                    mine.Add(utxo);
                }
            }
            mine.Sort(delegate(Utxo a, Utxo b) { return b.Amount.CompareTo(a.Amount); });

            long sum = 0;
            List<Utxo> selected = new List<Utxo>();
            foreach (Utxo utxo in mine)
            {
                selected.Add(utxo);
                sum += utxo.Amount;
                if (sum >= amount) break;
            }
            if (sum < amount)
            {
                throw new InvalidOperationException("Unzureichendes Guthaben: " + sum + " SVC.");
            }

            long now = UnixSeconds();
            string txid = Crypto.ToHex(Crypto.Sha512(Encoding.UTF8.GetBytes(
                sender.Address + recipient + amount + now + Guid.NewGuid().ToString("N"))))
                .Substring(0, 32);
            string canonical = sender.Address + "|" + recipient + "|" + amount + "|" + txid;
            Dictionary<string, string> signature = BuildSignature(sender, canonical);
            Dictionary<string, string> transaction = new Dictionary<string, string>();
            transaction["tx_type"] = "savecoins-tx-v1";
            transaction["tx_txid"] = txid;
            transaction["tx_from"] = sender.Address;
            transaction["tx_to"] = recipient;
            transaction["tx_amount"] = amount.ToString();
            transaction["tx_change"] = (sum - amount).ToString();
            transaction["tx_inputs"] = string.Join(",", selected.ConvertAll(
                delegate(Utxo utxo) { return utxo.TxId; }).ToArray());
            transaction["message"] = canonical;
            foreach (KeyValuePair<string, string> pair in signature)
            {
                transaction[pair.Key] = pair.Value;
            }

            string directory = Path.Combine(BaseDirectory, "transactions");
            if (!Directory.Exists(directory))
            {
                Directory.CreateDirectory(directory);
            }
            string path = Path.Combine(directory, txid + ".tx");
            WriteMap(path, transaction);
            UpdateKeyIndex(sender.Path, sender.Index + 1);

            Console.WriteLine("Transaktion erstellt : " + txid);
            Console.WriteLine("Betrag               : " + amount + " SVC an " + recipient);
            Console.WriteLine("Datei                : " + path);
            Console.WriteLine("Signatur-Index       : " + sender.Index);
            Console.WriteLine("Verifikation         : verify --file \"" + path +
                              "\" --message \"" + canonical + "\"");
            return 0;
        }

        private static int BroadcastTransaction(string[] args)
        {
            string file = Arg(args, "--file", "");
            string endpoint = Arg(args, "--node", "");
            string payload = Convert.ToBase64String(Encoding.UTF8.GetBytes(File.ReadAllText(file)));

            using (TcpClient client = ConnectRemote(endpoint, args))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("TX|" + payload);
                string answer = reader.ReadLine();
                Console.WriteLine("Node-Antwort: " + answer);
                return answer != null && answer.StartsWith("OK|", StringComparison.Ordinal) ? 0 : 1;
            }
        }

        /// <summary>
        /// Liest die Kette vom Node, verifiziert jeden Coinbase-Block unabhängig
        /// und schreibt noch nicht beanspruchte Rewards ins lokale Demo-Ledger.
        /// TXID ist die Blockhash - damit ist eine doppelte Gutschrift ausgeschlossen.
        /// </summary>
        private static int ClaimRewards(string[] args)
        {
            string endpoint = Arg(args, "--node", "");
            string address = ResolveAddress(Arg(args, "--address",
                Arg(args, "--name", "patri")));

            List<string> candidateHashes = new List<string>();
            List<string> candidateHeaders = new List<string>();
            List<string> candidateHeights = new List<string>();

            using (TcpClient client = ConnectRemote(endpoint, args))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("CHAIN");
                string line;
                while ((line = reader.ReadLine()) != null && line != "END")
                {
                    string[] parts = line.Split('|');
                    if (parts.Length < 5 || parts[0] != "BLOCK") continue;
                    if (!string.Equals(parts[4], address, StringComparison.Ordinal)) continue;
                    candidateHeights.Add(parts[1]);
                    candidateHashes.Add(parts[2]);
                    candidateHeaders.Add(parts[3]);
                }
            }

            List<Utxo> utxos = LoadUtxos();
            HashSet<string> known = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            foreach (Utxo utxo in utxos)
            {
                known.Add(utxo.TxId);
            }

            int claimed = 0;
            long total = 0;
            int rejected = 0;
            byte[] binding = Crypto.CoinbaseRoot(address);

            for (int i = 0; i < candidateHashes.Count; i++)
            {
                if (known.Contains(candidateHashes[i])) continue;

                bool valid = false;
                try
                {
                    byte[] headerBytes = Crypto.FromHex(candidateHeaders[i]);
                    byte[] expectedHash = Crypto.FromHex(candidateHashes[i]);
                    byte[] actualHash = Crypto.DoubleSha512(headerBytes);
                    BlockHeader header = headerBytes.Length == 152
                        ? BlockHeader.FromBytes(headerBytes) : null;
                    valid = header != null && header.Version == 1 &&
                        string.Equals(Crypto.ToHex(actualHash), Crypto.ToHex(expectedHash),
                            StringComparison.OrdinalIgnoreCase) &&
                        Crypto.CountLeadingZeroBits(actualHash) >= header.DifficultyBits &&
                        string.Equals(Crypto.ToHex(header.MerkleRoot), Crypto.ToHex(binding),
                            StringComparison.OrdinalIgnoreCase);
                }
                catch { }

                if (!valid)
                {
                    rejected++;
                    continue;
                }

                Utxo utxo = new Utxo();
                utxo.TxId = candidateHashes[i];
                utxo.Address = address;
                utxo.Amount = 50;
                utxo.Time = UnixSeconds();
                utxos.Add(utxo);
                Console.WriteLine("Block #" + candidateHeights[i] + " eingeloest: " +
                                  candidateHashes[i]);
                claimed++;
                total += 50;
            }

            if (claimed > 0)
            {
                SaveUtxos(utxos);
                AppendHistory("CLAIM " + claimed + " Blocks, " + total + " SVC -> " + address);
            }

            Console.WriteLine("Adresse        : " + address);
            Console.WriteLine("Rewards geholt : " + claimed + " (" + total + " SVC)");
            Console.WriteLine("Abgelehnt      : " + rejected + " (ungueltige Coinbase-Bloecke)");
            long balance = 0;
            int count = 0;
            foreach (Utxo utxo in LoadUtxos())
            {
                if (string.Equals(utxo.Address, address, StringComparison.Ordinal))
                {
                    balance += utxo.Amount;
                    count++;
                }
            }
            Console.WriteLine("Guthaben       : " + balance + " SVC (" + count + " UTXOs)");
            return 0;
        }

        private static int SyncNode(string[] args)
        {
            string endpoint = Arg(args, "--node", "");
            using (TcpClient client = ConnectRemote(endpoint, args))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("STATUS");
                Console.WriteLine(reader.ReadLine());

                if (HasFlag(args, "--chain"))
                {
                    writer.WriteLine("CHAIN");
                    string line;
                    while ((line = reader.ReadLine()) != null && line != "END")
                    {
                        Console.WriteLine(line);
                    }
                }
                if (HasFlag(args, "--mempool"))
                {
                    writer.WriteLine("MEMPOOL");
                    string line;
                    while ((line = reader.ReadLine()) != null && line != "END")
                    {
                        Console.WriteLine(line);
                    }
                }
            }
            return 0;
        }

        private static void PrintHelp()
        {
            Console.WriteLine("SaveCoins Post-Quantum Wallet CLI (Demo)");
            Console.WriteLine("Verfahren: Lamport-OTS in SHA-512-Merkle-Baum, " + LeafCount +
                              " Einmal-Signaturen pro Wallet");
            Console.WriteLine();
            Console.WriteLine("  SaveCoins.Wallet.exe new --name <name>");
            Console.WriteLine("  SaveCoins.Wallet.exe list");
            Console.WriteLine("  SaveCoins.Wallet.exe show --name <name> [--private]");
            Console.WriteLine("  SaveCoins.Wallet.exe address --name <name>");
            Console.WriteLine("  SaveCoins.Wallet.exe balance --name <name> | --address <addr>");
            Console.WriteLine("  SaveCoins.Wallet.exe credit --address <addr> --amount <n> [--txid <id>]");
            Console.WriteLine("  SaveCoins.Wallet.exe transfer --from <name> --to <name|addr> --amount <n>");
            Console.WriteLine("  SaveCoins.Wallet.exe sign --name <name> --message <text>");
            Console.WriteLine("  SaveCoins.Wallet.exe verify --file <sig> --message <text> [--address <addr>]");
            Console.WriteLine("  SaveCoins.Wallet.exe tx --from <name> --to <name|addr> --amount <n>");
            Console.WriteLine("  SaveCoins.Wallet.exe sync --node <host:port|onion:port> [--tor <proxy>] [--chain] [--mempool]");
            Console.WriteLine("  SaveCoins.Wallet.exe claim --node <endpoint> [--name <name>] [--tor <proxy>]");
            Console.WriteLine("  SaveCoins.Wallet.exe broadcast --node <endpoint> --file <tx> [--tor <proxy>]");
            Console.WriteLine("  SaveCoins.Wallet.exe help");
        }
    }
}

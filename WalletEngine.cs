using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Net.Sockets;
using System.Text;
using SaveCoins.Core;

namespace SaveCoins.WalletEngine
{
    public sealed class WalletKey
    {
        public string Name;
        public string Path;
        public byte[] Seed;
        public int Index;
        public byte[] Root;
        public string Address;
        public int Height;
    }

    public sealed class Utxo
    {
        public string TxId;
        public string Address;
        public long Amount;
        public long Time;
    }

    public sealed class HistoryEntry
    {
        public string Time;
        public string Type;
        public string Text;
    }

    public sealed class TransactionDraft
    {
        public string TxId;
        public string From;
        public string To;
        public long Amount;
        public string Canonical;
        public string FilePath;
        public int SignatureIndex;
    }

    public sealed class NodeStatus
    {
        public long Height;
        public string Tip;
        public int Peers;
        public int Mempool;
    }

    public sealed class WalletConfig
    {
        public string Node = "127.0.0.1:9400";
        public string TorProxy = "127.0.0.1:9050";
        public bool UseTor;
        public string LastWallet = "patri";
    }

    /// <summary>
    /// Gemeinsame Wallet-Logik für CLI und GUI: PQ-Schlüssel, UTXO-Ledger,
    /// Transaktionen, Verlauf, Kontakte, Node-RPC (optional über Tor).
    /// </summary>
    public static class Engine
    {
        public const int TreeHeight = 4;
        public const int LeafCount = 1 << TreeHeight;
        public const int HashSize = 64;
        public const int LamportBits = 256;
        private const string KeyType = "pq-merkle-lamport-v1";
        private const string SigType = "savecoins-pq-sig-v1";

        public static string Directory
        {
            get { return AppDomain.CurrentDomain.BaseDirectory; }
        }

        private static string WalletDirectory
        {
            get { return Path.Combine(Directory, "wallet"); }
        }

        private static string SignatureDirectory
        {
            get { return Path.Combine(Directory, "signatures"); }
        }

        private static string TransactionDirectory
        {
            get { return Path.Combine(Directory, "transactions"); }
        }

        private static string LedgerPath
        {
            get { return Path.Combine(Directory, "ledger.txt"); }
        }

        private static string HistoryPath
        {
            get { return Path.Combine(Directory, "history.txt"); }
        }

        private static string ContactPath
        {
            get { return Path.Combine(WalletDirectory, "contacts.txt"); }
        }

        private static string ConfigPath
        {
            get { return Path.Combine(Directory, "wallet.config"); }
        }

        private static void EnsureDirectories()
        {
            if (!System.IO.Directory.Exists(WalletDirectory)) System.IO.Directory.CreateDirectory(WalletDirectory);
            if (!System.IO.Directory.Exists(SignatureDirectory)) System.IO.Directory.CreateDirectory(SignatureDirectory);
            if (!System.IO.Directory.Exists(TransactionDirectory)) System.IO.Directory.CreateDirectory(TransactionDirectory);
        }

        private static Dictionary<string, string> ReadMap(string path)
        {
            Dictionary<string, string> result = new Dictionary<string, string>();
            foreach (string raw in File.ReadAllLines(path))
            {
                string line = raw.Trim();
                if (line.Length == 0 || line.StartsWith("#")) continue;
                int index = line.IndexOf('=');
                if (index > 0) result[line.Substring(0, index)] = line.Substring(index + 1);
            }
            return result;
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

        private static void WriteInt32LE(byte[] target, int offset, int value)
        {
            for (int i = 0; i < 4; i++) target[offset + i] = (byte)(value >> (8 * i));
        }

        private static void WriteInt16LE(byte[] target, int offset, int value)
        {
            for (int i = 0; i < 2; i++) target[offset + i] = (byte)(value >> (8 * i));
        }

        private static byte[] Concat(params byte[][] arrays)
        {
            int length = 0;
            for (int i = 0; i < arrays.Length; i++) length += arrays[i].Length;
            byte[] result = new byte[length];
            int offset = 0;
            for (int i = 0; i < arrays.Length; i++)
            {
                Buffer.BlockCopy(arrays[i], 0, result, offset, arrays[i].Length);
                offset += arrays[i].Length;
            }
            return result;
        }

        private static byte[] Secret(byte[] seed, int index, int bit, int choice)
        {
            byte[] input = new byte[40];
            Buffer.BlockCopy(seed, 0, input, 0, 32);
            input[32] = (byte)'L';
            WriteInt32LE(input, 33, index);
            WriteInt16LE(input, 37, (short)bit);
            input[39] = (byte)choice;
            return Crypto.Sha512(input);
        }

        private static byte[] LamportPublicKey(byte[] seed, int index)
        {
            byte[] key = new byte[LamportBits * 2 * HashSize];
            for (int bit = 0; bit < LamportBits; bit++)
            {
                int offset = bit * 2 * HashSize;
                Buffer.BlockCopy(Crypto.Sha512(Secret(seed, index, bit, 0)), 0, key, offset, HashSize);
                Buffer.BlockCopy(Crypto.Sha512(Secret(seed, index, bit, 1)), 0, key, offset + HashSize, HashSize);
            }
            return key;
        }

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
                byte[] combined = (position & 1) == 0 ? Concat(node, sibling) : Concat(sibling, node);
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

        private static Dictionary<string, string> BuildSignature(WalletKey key, string message)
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

            Dictionary<string, string> map = new Dictionary<string, string>();
            map["type"] = SigType;
            map["index"] = key.Index.ToString(CultureInfo.InvariantCulture);
            map["address"] = key.Address;
            map["root"] = Crypto.ToHex(key.Root);
            map["sig"] = Crypto.ToHex(signature);
            map["pk"] = Crypto.ToHex(LamportPublicKey(key.Seed, key.Index));
            map["path"] = Crypto.ToHex(path);
            return map;
        }

        public static List<string> ListWallets()
        {
            EnsureDirectories();
            List<string> result = new List<string>();
            foreach (string file in System.IO.Directory.GetFiles(WalletDirectory, "*.pqkey"))
            {
                result.Add(Path.GetFileNameWithoutExtension(file));
            }
            result.Sort(StringComparer.OrdinalIgnoreCase);
            return result;
        }

        public static WalletKey CreateWallet(string name)
        {
            if (string.IsNullOrEmpty(name) || name.IndexOfAny(Path.GetInvalidFileNameChars()) >= 0)
            {
                throw new ArgumentException("Ungueltiger Wallet-Name.");
            }
            EnsureDirectories();
            string path = Path.Combine(WalletDirectory, name + ".pqkey");
            if (File.Exists(path))
            {
                throw new InvalidOperationException("Wallet existiert bereits: " + name);
            }

            byte[] seed = new byte[32];
            using (System.Security.Cryptography.RNGCryptoServiceProvider rng =
                new System.Security.Cryptography.RNGCryptoServiceProvider())
            {
                rng.GetBytes(seed);
            }
            byte[] root = BuildTree(seed)[TreeHeight][0];

            WalletKey key = new WalletKey();
            key.Name = name;
            key.Path = path;
            key.Seed = seed;
            key.Index = 0;
            key.Root = root;
            key.Address = AddressFromRoot(root);
            key.Height = TreeHeight;
            SaveWallet(key);
            AppendHistory("CREATE", "Wallet " + name + " " + key.Address);
            return key;
        }

        private static void SaveWallet(WalletKey key)
        {
            Dictionary<string, string> map = new Dictionary<string, string>();
            map["type"] = KeyType;
            map["height"] = key.Height.ToString(CultureInfo.InvariantCulture);
            map["seed"] = Crypto.ToHex(key.Seed);
            map["index"] = key.Index.ToString(CultureInfo.InvariantCulture);
            map["root"] = Crypto.ToHex(key.Root);
            map["address"] = key.Address;
            WriteMap(key.Path, map);
        }

        public static WalletKey LoadWallet(string name)
        {
            string path = Path.Combine(WalletDirectory, name + ".pqkey");
            if (!File.Exists(path))
            {
                throw new FileNotFoundException("Wallet nicht gefunden: " + name);
            }
            Dictionary<string, string> map = ReadMap(path);
            if (!map.ContainsKey("type") || map["type"] != KeyType)
            {
                throw new InvalidDataException("Unbekanntes Wallet-Format.");
            }
            WalletKey key = new WalletKey();
            key.Name = name;
            key.Path = path;
            key.Seed = Crypto.FromHex(map["seed"]);
            key.Index = int.Parse(map["index"], CultureInfo.InvariantCulture);
            key.Root = Crypto.FromHex(map["root"]);
            key.Address = map["address"];
            key.Height = map.ContainsKey("height")
                ? int.Parse(map["height"], CultureInfo.InvariantCulture) : TreeHeight;
            if (key.Seed.Length != 32 || key.Root.Length != HashSize ||
                key.Index < 0 || key.Index >= LeafCount)
            {
                throw new InvalidDataException("Ungueltiger Wallet-Inhalt.");
            }
            return key;
        }

        public static void ConsumeSignatureIndex(WalletKey key)
        {
            key.Index++;
            SaveWallet(key);
        }

        public static List<Utxo> LoadUtxos()
        {
            List<Utxo> result = new List<Utxo>();
            if (!File.Exists(LedgerPath)) return result;
            foreach (string raw in File.ReadAllLines(LedgerPath))
            {
                string line = raw.Trim();
                if (line.Length == 0 || line.StartsWith("#")) continue;
                string[] parts = line.Split('|');
                if (parts.Length != 4) continue;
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
            lines.Add("# SaveCoins Demo-Ledger");
            foreach (Utxo utxo in utxos)
            {
                lines.Add(utxo.TxId + "|" + utxo.Address + "|" +
                          utxo.Amount.ToString(CultureInfo.InvariantCulture) + "|" +
                          utxo.Time.ToString(CultureInfo.InvariantCulture));
            }
            File.WriteAllLines(LedgerPath, lines.ToArray());
        }

        public static long Balance(string address, out int count)
        {
            long balance = 0;
            count = 0;
            foreach (Utxo utxo in LoadUtxos())
            {
                if (string.Equals(utxo.Address, address, StringComparison.Ordinal))
                {
                    balance += utxo.Amount;
                    count++;
                }
            }
            return balance;
        }

        public static void AppendHistory(string type, string text)
        {
            File.AppendAllText(HistoryPath, DateTime.Now.ToString("HH:mm:ss") + " " +
                                            type + " " + text + Environment.NewLine);
        }

        public static List<HistoryEntry> History()
        {
            List<HistoryEntry> result = new List<HistoryEntry>();
            if (!File.Exists(HistoryPath)) return result;
            foreach (string raw in File.ReadAllLines(HistoryPath))
            {
                string[] parts = raw.Split(new char[] { ' ' }, 3);
                if (parts.Length < 3) continue;
                HistoryEntry entry = new HistoryEntry();
                entry.Time = parts[0];
                entry.Type = parts[1];
                entry.Text = parts[2];
                result.Add(entry);
            }
            result.Reverse();
            return result;
        }

        public static void Credit(string address, long amount, string txid)
        {
            if (amount <= 0) throw new ArgumentException("Betrag muss positiv sein.");
            List<Utxo> utxos = LoadUtxos();
            Utxo utxo = new Utxo();
            utxo.TxId = string.IsNullOrEmpty(txid) ? "faucet-" + Guid.NewGuid().ToString("N") : txid;
            utxo.Address = address;
            utxo.Amount = amount;
            utxo.Time = (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
            utxos.Add(utxo);
            SaveUtxos(utxos);
            AppendHistory("CREDIT", amount + " SVC an " + address);
        }

        private static List<Utxo> SelectUtxos(string address, long amount, out long sum)
        {
            List<Utxo> candidate = new List<Utxo>();
            foreach (Utxo utxo in LoadUtxos())
            {
                if (string.Equals(utxo.Address, address, StringComparison.Ordinal))
                {
                    candidate.Add(utxo);
                }
            }
            candidate.Sort(delegate(Utxo a, Utxo b) { return b.Amount.CompareTo(a.Amount); });
            List<Utxo> selected = new List<Utxo>();
            sum = 0;
            foreach (Utxo utxo in candidate)
            {
                selected.Add(utxo);
                sum += utxo.Amount;
                if (sum >= amount) break;
            }
            if (sum < amount)
            {
                throw new InvalidOperationException("Unzureichendes Guthaben: " + sum + " SVC.");
            }
            return selected;
        }

        public static TransactionDraft CreateTransaction(WalletKey key, string toAddress, long amount)
        {
            long sum;
            List<Utxo> selected = SelectUtxos(key.Address, amount, out sum);
            long now = (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
            string txid = Crypto.ToHex(Crypto.Sha512(Encoding.UTF8.GetBytes(
                key.Address + toAddress + amount + now + Guid.NewGuid().ToString("N"))))
                .Substring(0, 32);
            string canonical = key.Address + "|" + toAddress + "|" +
                amount.ToString(CultureInfo.InvariantCulture) + "|" + txid;

            Dictionary<string, string> signature = BuildSignature(key, canonical);
            Dictionary<string, string> transaction = new Dictionary<string, string>();
            transaction["tx_type"] = "savecoins-tx-v1";
            transaction["tx_txid"] = txid;
            transaction["tx_from"] = key.Address;
            transaction["tx_to"] = toAddress;
            transaction["tx_amount"] = amount.ToString(CultureInfo.InvariantCulture);
            transaction["tx_change"] = (sum - amount).ToString(CultureInfo.InvariantCulture);
            transaction["tx_inputs"] = string.Join(",", selected.ConvertAll(
                delegate(Utxo utxo) { return utxo.TxId; }).ToArray());
            transaction["message"] = canonical;
            foreach (KeyValuePair<string, string> pair in signature)
            {
                transaction[pair.Key] = pair.Value;
            }

            string path = Path.Combine(TransactionDirectory, txid + ".tx");
            WriteMap(path, transaction);
            AppendHistory("TX", amount + " SVC an " + toAddress + " (" + txid + ")");

            TransactionDraft draft = new TransactionDraft();
            draft.TxId = txid;
            draft.From = key.Address;
            draft.To = toAddress;
            draft.Amount = amount;
            draft.Canonical = canonical;
            draft.FilePath = path;
            draft.SignatureIndex = key.Index;
            ConsumeSignatureIndex(key);
            return draft;
        }

        public static string SignMessage(WalletKey key, string message)
        {
            Dictionary<string, string> signature = BuildSignature(key, message);
            string path = Path.Combine(SignatureDirectory,
                key.Name + "." + key.Index + ".sig");
            WriteMap(path, signature);
            AppendHistory("SIGN", "Nachricht mit Index " + key.Index + " signiert");
            ConsumeSignatureIndex(key);
            return path;
        }

        public static bool VerifySignature(string file, string message)
        {
            if (!File.Exists(file)) throw new FileNotFoundException(file);
            Dictionary<string, string> map = ReadMap(file);
            if (!map.ContainsKey("type") || map["type"] != SigType) return false;

            int index = int.Parse(map["index"], CultureInfo.InvariantCulture);
            byte[] root = Crypto.FromHex(map["root"]);
            byte[] signature = Crypto.FromHex(map["sig"]);
            byte[] publicKey = Crypto.FromHex(map["pk"]);
            byte[] path = Crypto.FromHex(map["path"]);
            bool valid = index >= 0 && index < LeafCount &&
                         signature.Length == LamportBits * HashSize &&
                         publicKey.Length == LamportBits * 2 * HashSize &&
                         path.Length == TreeHeight * HashSize && root.Length == HashSize;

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
                byte[] computed = RootFromPath(Crypto.Sha512(publicKey), path, index);
                valid = string.Equals(Crypto.ToHex(computed), Crypto.ToHex(root),
                    StringComparison.Ordinal);
            }
            if (valid)
            {
                valid = string.Equals(AddressFromRoot(root), map["address"], StringComparison.Ordinal);
            }
            return valid;
        }

        /// <summary>
        /// Liest die Kette vom Node und schreibt alle verifizierten, noch nicht
        /// beanspruchten Coinbase-Rewards für die Adresse ins Demo-Ledger.
        /// Die Blockhash dient als TXID und verhindert doppelte Gutschriften.
        /// </summary>
        public static int ClaimRewards(WalletConfig config, string address,
            out long total, out int rejected)
        {
            List<string> hashes = new List<string>();
            List<string> heights = new List<string>();
            List<string> headers = new List<string>();

            using (TcpClient client = Connect(config.Node, config.TorProxy, config.UseTor))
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
                    heights.Add(parts[1]);
                    hashes.Add(parts[2]);
                    headers.Add(parts[3]);
                }
            }

            List<Utxo> utxos = LoadUtxos();
            HashSet<string> known = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            foreach (Utxo utxo in utxos) known.Add(utxo.TxId);

            byte[] binding = Crypto.CoinbaseRoot(address);
            total = 0;
            rejected = 0;
            int claimed = 0;
            long now = (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;

            for (int i = 0; i < hashes.Count; i++)
            {
                if (known.Contains(hashes[i])) continue;

                bool valid = false;
                try
                {
                    byte[] headerBytes = Crypto.FromHex(headers[i]);
                    byte[] expected = Crypto.FromHex(hashes[i]);
                    byte[] actual = Crypto.DoubleSha512(headerBytes);
                    BlockHeader header = headerBytes.Length == 152
                        ? BlockHeader.FromBytes(headerBytes) : null;
                    valid = header != null && header.Version == 1 &&
                        string.Equals(Crypto.ToHex(actual), Crypto.ToHex(expected),
                            StringComparison.OrdinalIgnoreCase) &&
                        Crypto.CountLeadingZeroBits(actual) >= header.DifficultyBits &&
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
                utxo.TxId = hashes[i];
                utxo.Address = address;
                utxo.Amount = 50;
                utxo.Time = now;
                utxos.Add(utxo);
                total += 50;
                claimed++;
            }

            if (claimed > 0)
            {
                SaveUtxos(utxos);
                AppendHistory("CLAIM", claimed + " Blocks, " + total + " SVC -> " + address);
            }
            return claimed;
        }

        private static TcpClient Connect(string endpoint, string torProxy, bool useTor)
        {
            int colon = endpoint.LastIndexOf(':');
            string host = endpoint.Substring(0, colon);
            int port = int.Parse(endpoint.Substring(colon + 1), CultureInfo.InvariantCulture);
            bool onion = host.EndsWith(".onion", StringComparison.OrdinalIgnoreCase);
            if (!useTor && !onion)
            {
                TcpClient client = new TcpClient();
                client.Connect(host, port);
                return client;
            }
            if (string.IsNullOrEmpty(torProxy)) torProxy = "127.0.0.1:9050";
            int proxyColon = torProxy.LastIndexOf(':');
            string proxyHost = torProxy.Substring(0, proxyColon);
            int proxyPort;
            if (!int.TryParse(torProxy.Substring(proxyColon + 1), out proxyPort)) proxyPort = 9050;
            return Socks5.Connect(host, port, proxyHost, proxyPort);
        }

        public static NodeStatus QueryNode(WalletConfig config)
        {
            using (TcpClient client = Connect(config.Node, config.TorProxy, config.UseTor))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("STATUS");
                string answer = reader.ReadLine();
                if (answer == null || !answer.StartsWith("STATUS|", StringComparison.Ordinal))
                {
                    throw new IOException("Unerwartete Node-Antwort: " + answer);
                }
                string[] parts = answer.Split('|');
                NodeStatus status = new NodeStatus();
                long height;
                long.TryParse(parts[1], out height);
                status.Height = height;
                status.Tip = parts.Length > 2 ? parts[2] : "-";
                int peers;
                int.TryParse(parts.Length > 3 ? parts[3] : "0", out peers);
                status.Peers = peers;
                int mempool;
                int.TryParse(parts.Length > 4 ? parts[4] : "0", out mempool);
                status.Mempool = mempool;
                return status;
            }
        }

        public static string Broadcast(string file, WalletConfig config)
        {
            string payload = Convert.ToBase64String(Encoding.UTF8.GetBytes(File.ReadAllText(file)));
            using (TcpClient client = Connect(config.Node, config.TorProxy, config.UseTor))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("TX|" + payload);
                string answer = reader.ReadLine();
                if (answer != null && answer.StartsWith("OK|", StringComparison.Ordinal))
                {
                    AppendHistory("BROADCAST", answer);
                }
                return answer;
            }
        }

        public static List<KeyValuePair<string, string>> Contacts()
        {
            List<KeyValuePair<string, string>> result = new List<KeyValuePair<string, string>>();
            if (!File.Exists(ContactPath)) return result;
            foreach (string raw in File.ReadAllLines(ContactPath))
            {
                string[] parts = raw.Split('|');
                if (parts.Length == 2)
                {
                    result.Add(new KeyValuePair<string, string>(parts[0], parts[1]));
                }
            }
            return result;
        }

        public static void AddContact(string name, string address)
        {
            if (string.IsNullOrEmpty(name) || string.IsNullOrEmpty(address))
            {
                throw new ArgumentException("Name und Adresse werden benötigt.");
            }
            List<string> lines = new List<string>();
            if (File.Exists(ContactPath))
            {
                foreach (string raw in File.ReadAllLines(ContactPath))
                {
                    if (!raw.StartsWith(name + "|", StringComparison.OrdinalIgnoreCase))
                    {
                        lines.Add(raw);
                    }
                }
            }
            lines.Add(name + "|" + address);
            File.WriteAllLines(ContactPath, lines.ToArray());
        }

        public static void RemoveContact(string name)
        {
            if (!File.Exists(ContactPath)) return;
            List<string> lines = new List<string>();
            foreach (string raw in File.ReadAllLines(ContactPath))
            {
                if (!raw.StartsWith(name + "|", StringComparison.OrdinalIgnoreCase))
                {
                    lines.Add(raw);
                }
            }
            File.WriteAllLines(ContactPath, lines.ToArray());
        }

        public static WalletConfig LoadConfig()
        {
            WalletConfig config = new WalletConfig();
            if (!File.Exists(ConfigPath)) return config;
            Dictionary<string, string> map = ReadMap(ConfigPath);
            if (map.ContainsKey("node")) config.Node = map["node"];
            if (map.ContainsKey("tor")) config.TorProxy = map["tor"];
            if (map.ContainsKey("usetor")) config.UseTor = map["usetor"] == "1";
            if (map.ContainsKey("lastWallet")) config.LastWallet = map["lastWallet"];
            return config;
        }

        public static void SaveConfig(WalletConfig config)
        {
            Dictionary<string, string> map = new Dictionary<string, string>();
            map["node"] = config.Node;
            map["tor"] = config.TorProxy;
            map["usetor"] = config.UseTor ? "1" : "0";
            map["lastWallet"] = config.LastWallet;
            WriteMap(ConfigPath, map);
        }
    }
}

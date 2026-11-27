using System;
using System.Diagnostics;
using System.Globalization;
using System.IO;
using System.Net.Sockets;
using System.Text;
using System.Threading;
using SaveCoins.Core;
using SaveCoins.WalletEngine;

namespace SaveCoins.Cli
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

            string command = args[0].ToLowerInvariant();
            if (command == "mine")
            {
                return HasArg(args, "--loop") ? MineLoop(args) : Mine(args);
            }
            if (command == "verify")
            {
                return Verify(args);
            }

            PrintHelp();
            return 1;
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

        private static bool HasArg(string[] args, string name)
        {
            for (int i = 1; i < args.Length; i++)
            {
                if (string.Equals(args[i], name, StringComparison.OrdinalIgnoreCase))
                {
                    return true;
                }
            }
            return false;
        }

        private static TcpClient Connect(string endpoint, string tor)
        {
            int colon = endpoint.LastIndexOf(':');
            if (colon <= 0)
            {
                throw new ArgumentException("Ungueltiger Node-Endpoint: " + endpoint);
            }
            string host = endpoint.Substring(0, colon);
            int port;
            if (!int.TryParse(endpoint.Substring(colon + 1), out port) || port < 1 || port > 65535)
            {
                throw new ArgumentException("Ungueltiger Node-Port: " + endpoint);
            }

            bool onion = host.EndsWith(".onion", StringComparison.OrdinalIgnoreCase);
            if (string.IsNullOrEmpty(tor) && !onion)
            {
                TcpClient direct = new TcpClient();
                direct.Connect(host, port);
                return direct;
            }
            if (string.IsNullOrEmpty(tor))
            {
                tor = "127.0.0.1:9050";
            }
            int proxyColon = tor.LastIndexOf(':');
            int proxyPort;
            if (proxyColon <= 0 || !int.TryParse(tor.Substring(proxyColon + 1), out proxyPort))
            {
                proxyPort = 9050;
            }
            return Socks5.Connect(host, port, tor.Substring(0, proxyColon), proxyPort);
        }

        private static string[] QueryTip(string endpoint, string tor)
        {
            using (TcpClient client = Connect(endpoint, tor))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("TIP");
                string answer = reader.ReadLine();
                if (answer == null || !answer.StartsWith("TIP|", StringComparison.Ordinal))
                {
                    throw new IOException("Node lieferte keinen TIP: " + answer);
                }
                return answer.Split('|');
            }
        }

        private static string SubmitBlock(string endpoint, string tor, string headerHex,
            string hashHex, string address)
        {
            using (TcpClient client = Connect(endpoint, tor))
            using (NetworkStream stream = client.GetStream())
            using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
            using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
            {
                writer.AutoFlush = true;
                writer.WriteLine("SUBMIT|" + headerHex + "|" + hashHex + "|" + address);
                return reader.ReadLine();
            }
        }

        private static long UnixSeconds()
        {
            return (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
        }

        /// <summary>
        /// Dauerbetrieb: nach jedem akzeptierten Block wird erneut TIP vom
        /// Node geholt und auf die neue Spitze gebaut (Kette wächst automatisch).
        /// </summary>
        private static int MineLoop(string[] args)
        {
            int maxBlocks;
            if (!int.TryParse(Arg(args, "--blocks", "0"), out maxBlocks) || maxBlocks < 0)
            {
                Console.Error.WriteLine("Ungueltige Blockzahl (--blocks).");
                return 1;
            }
            long duration;
            if (!long.TryParse(Arg(args, "--duration", "0"), out duration) || duration < 0)
            {
                Console.Error.WriteLine("Ungueltige Dauer (--duration in Sekunden).");
                return 1;
            }

            Stopwatch total = Stopwatch.StartNew();
            int blocks = 0;
            bool cancel = false;
            ConsoleCancelEventHandler handler = delegate(object sender, ConsoleCancelEventArgs e)
            {
                e.Cancel = true;
                cancel = true;
                Console.WriteLine("Dauerbetrieb wird beendet ...");
            };
            Console.CancelKeyPress += handler;

            while (!cancel &&
                   (maxBlocks == 0 || blocks < maxBlocks) &&
                   (duration == 0 || total.Elapsed.TotalSeconds < duration))
            {
                Console.WriteLine();
                Console.WriteLine("=== Block " + (blocks + 1) + " | Laufzeit " +
                                  total.Elapsed.TotalSeconds.ToString("N0") + " s ===");
                int code = Mine(args);
                if (code == 0)
                {
                    blocks++;
                }
                else if (code == 2)
                {
                    break;
                }
                else
                {
                    Console.WriteLine("Runde ohne Erfolg (Code " + code +
                                      "). Neuer Versuch in 2 s ...");
                    Thread.Sleep(2000);
                }
            }

            Console.CancelKeyPress -= handler;
            Console.WriteLine();
            Console.WriteLine("Dauerbetrieb beendet: " + blocks + " Bloecke in " +
                              total.Elapsed.TotalSeconds.ToString("N0") + " s.");
            return blocks > 0 ? 0 : 2;
        }

        private static int Mine(string[] args)
        {
            string node = Arg(args, "--node", "");
            string tor = Arg(args, "--tor", "");
            bool explicitDifficulty = HasArg(args, "--difficulty");

            int difficulty = Crypto.InitialDifficulty;
            if (explicitDifficulty &&
                (!int.TryParse(Arg(args, "--difficulty",
                    Crypto.InitialDifficulty.ToString(CultureInfo.InvariantCulture)),
                    out difficulty) ||
                 difficulty < 1 || difficulty > 64))
            {
                Console.Error.WriteLine("Ungueltige Difficulty (1..64).");
                return 1;
            }

            string previousHashHex = "";
            if (node.Length > 0)
            {
                try
                {
                    string[] tip = QueryTip(node, tor);
                    if (tip.Length >= 3 && tip[2] != "-")
                    {
                        previousHashHex = tip[2];
                        if (!explicitDifficulty && tip.Length >= 4)
                        {
                            int nodeDifficulty;
                            if (int.TryParse(tip[3], out nodeDifficulty) &&
                                nodeDifficulty >= 1 && nodeDifficulty <= 64)
                            {
                                difficulty = nodeDifficulty;
                            }
                        }
                        Console.WriteLine("Node-Tip   : Hoehe " + tip[1] + ", " +
                                          tip[2].Substring(0, 16) + "...");
                    }
                }
                catch (Exception ex)
                {
                    Console.Error.WriteLine("Node nicht erreichbar: " + ex.Message);
                    return 1;
                }
            }

            int threads;
            if (!int.TryParse(Arg(args, "--threads", Environment.ProcessorCount.ToString()),
                    out threads) || threads < 1 || threads > 64)
            {
                Console.Error.WriteLine("Ungueltige Threadzahl (1..64).");
                return 1;
            }

            long maxHashes;
            if (!long.TryParse(Arg(args, "--max", "0"), out maxHashes) || maxHashes < 0)
            {
                Console.Error.WriteLine("Ungueltiges --max.");
                return 1;
            }

            string message = Arg(args, "--message", "Hello SHA-512 PoW");
            string address = Arg(args, "--address", "");
            if (address.Length == 0)
            {
                string walletName = Arg(args, "--wallet", Engine.LoadConfig().LastWallet);
                try
                {
                    address = Engine.LoadWallet(walletName,
                        Arg(args, "--password", "")).Address;
                }
                catch
                {
                    address = "(nicht angegeben)";
                }
            }

            BlockHeader template = new BlockHeader();
            template.Version = 1;
            template.PreviousHash = previousHashHex.Length > 0
                ? Crypto.FromHex(previousHashHex)
                : Crypto.Sha512(Encoding.UTF8.GetBytes("genesis-prev-hash"));
            // Beim Testnetz-Bergbau ist die Reward-Adresse kryptografisch im
            // MerkleRoot gebunden (vom Knoten validiert).
            template.MerkleRoot = node.Length > 0
                ? Crypto.CoinbaseRoot(address)
                : Crypto.Sha512(Encoding.UTF8.GetBytes(message));
            template.Timestamp = UnixSeconds();
            template.DifficultyBits = difficulty;

            Console.WriteLine("SaveCoins CLI-Miner");
            Console.WriteLine("Difficulty : " + difficulty + " (erwartet 2^" + difficulty +
                              " = " + Math.Pow(2, difficulty).ToString("N0") + " Versuche)");
            Console.WriteLine("Threads    : " + threads);
            Console.WriteLine("Nachricht  : " + message);
            Console.WriteLine("Reward-Ziel: " + address);
            Console.WriteLine("Node       : " + (node.Length > 0 ? node + (tor.Length > 0 ? " via " + tor : "") : "kein (lokal)"));
            Console.WriteLine("Strg+C bricht ab.");
            Console.WriteLine();

            MiningState state = new MiningState();
            object sync = new object();
            Stopwatch stopwatch = Stopwatch.StartNew();

            ConsoleCancelEventHandler cancelHandler = delegate(object sender, ConsoleCancelEventArgs e)
            {
                e.Cancel = true;
                state.Cancel = true;
                Console.WriteLine("Abbruch angefordert ...");
            };
            Console.CancelKeyPress += cancelHandler;

            Thread[] workers = new Thread[threads];
            for (int t = 0; t < threads; t++)
            {
                workers[t] = new Thread(delegate()
                {
                    using (HashEngine engine = new HashEngine(template))
                    {
                        while (!state.Cancel && !state.Found)
                        {
                            long counter = Interlocked.Increment(ref state.Counter);
                            if (maxHashes > 0 && counter > maxHashes)
                            {
                                state.Cancel = true;
                                break;
                            }

                            ulong nonce = (ulong)(counter - 1);
                            byte[] hash = engine.Hash(nonce);
                            int zeros = Crypto.CountLeadingZeroBits(hash);
                            if (zeros > state.Best)
                            {
                                state.Best = zeros;
                            }

                            if (zeros >= difficulty)
                            {
                                lock (sync)
                                {
                                    if (!state.Found)
                                    {
                                        BlockHeader found = BlockHeader.Clone(template);
                                        found.Nonce = nonce;
                                        MineResult foundResult = new MineResult();
                                        foundResult.Nonce = nonce;
                                        foundResult.Hash = hash;
                                        foundResult.HeaderBytes = found.ToBytes();
                                        foundResult.LeadingZeros = zeros;
                                        foundResult.Hashes = counter;
                                        foundResult.ElapsedMs = stopwatch.Elapsed.TotalMilliseconds;
                                        state.Result = foundResult;
                                        state.Found = true;
                                        state.Cancel = true;
                                    }
                                }
                                break;
                            }
                        }
                    }
                });
                workers[t].IsBackground = true;
                workers[t].Start();
            }

            Thread reporter = new Thread(delegate()
            {
                while (!state.Cancel && !state.Found)
                {
                    Thread.Sleep(2000);
                    if (state.Cancel || state.Found)
                    {
                        break;
                    }
                    long done = Interlocked.Read(ref state.Counter);
                    double rate = done / Math.Max(0.001, stopwatch.Elapsed.TotalSeconds);
                    Console.WriteLine("  ... " + done.ToString("N0") + " Hashes | " +
                                      rate.ToString("N0") + " H/s | Rekord " +
                                      state.Best + " Nullbits");
                }
            });
            reporter.IsBackground = true;
            reporter.Start();

            for (int t = 0; t < threads; t++)
            {
                workers[t].Join();
            }
            state.Cancel = true;
            reporter.Join();
            Console.CancelKeyPress -= cancelHandler;

            Console.WriteLine();
            MineResult result = state.Result;
            if (result == null)
            {
                Console.WriteLine("Kein Block gefunden (abgebrochen oder --max erreicht).");
                return 2;
            }

            Console.WriteLine("BLOCK GEFUNDEN!");
            Console.WriteLine("Nonce     : " + result.Nonce);
            Console.WriteLine("Hash      : " + Crypto.ToHex(result.Hash));
            Console.WriteLine("Nullbits  : " + result.LeadingZeros + " (Ziel " + difficulty + ")");
            Console.WriteLine("Hashes    : " + result.Hashes.ToString("N0"));
            Console.WriteLine("Dauer     : " + result.ElapsedMs.ToString("N0") + " ms");
            Console.WriteLine("Rate      : " +
                (result.Hashes / Math.Max(0.001, result.ElapsedMs / 1000.0)).ToString("N0") + " H/s");
            string headerHex = Crypto.ToHex(result.HeaderBytes);
            Console.WriteLine("Header    : " +
                BitConverter.ToString(result.HeaderBytes).Replace("-", " "));
            Console.WriteLine("Reward    : 50 SVC an " + address);

            if (node.Length > 0)
            {
                try
                {
                    string answer = SubmitBlock(node, tor, headerHex,
                        Crypto.ToHex(result.Hash), address);
                    Console.WriteLine("Node-Submit: " + answer);
                    return answer != null && answer.StartsWith("OK|", StringComparison.Ordinal)
                        ? 0 : 3;
                }
                catch (Exception ex)
                {
                    Console.Error.WriteLine("Submit fehlgeschlagen: " + ex.Message);
                    return 3;
                }
            }
            return 0;
        }

        private static int Verify(string[] args)
        {
            try
            {
                byte[] headerBytes = Crypto.FromHex(Arg(args, "--header", ""));
                byte[] expected = Crypto.FromHex(Arg(args, "--hash", ""));
                byte[] actual = Crypto.DoubleSha512(headerBytes);
                BlockHeader header = BlockHeader.FromBytes(headerBytes);

                DateTime time = new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)
                    .AddSeconds(header.Timestamp);

                Console.WriteLine("Version    : " + header.Version);
                Console.WriteLine("Previous   : " + Crypto.ToHex(header.PreviousHash).Substring(0, 16) + "...");
                Console.WriteLine("MerkleRoot : " + Crypto.ToHex(header.MerkleRoot).Substring(0, 16) + "...");
                Console.WriteLine("Timestamp  : " + time.ToString("u"));
                Console.WriteLine("Difficulty : " + header.DifficultyBits);
                Console.WriteLine("Nonce      : " + header.Nonce);
                Console.WriteLine("Hash       : " + Crypto.ToHex(actual));
                Console.WriteLine("Erwartet   : " + Crypto.ToHex(expected));

                bool valid = string.Equals(Crypto.ToHex(actual), Crypto.ToHex(expected),
                    StringComparison.OrdinalIgnoreCase);
                int zeros = Crypto.CountLeadingZeroBits(actual);
                Console.WriteLine("PoW gueltig: " + valid);
                Console.WriteLine("Ziel erfuellt : " + (zeros >= header.DifficultyBits) +
                                  " (" + zeros + " >= " + header.DifficultyBits + ")");
                return valid && zeros >= header.DifficultyBits ? 0 : 1;
            }
            catch (Exception ex)
            {
                Console.Error.WriteLine("Fehler beim Verifizieren: " + ex.Message);
                return 1;
            }
        }

        private static void PrintHelp()
        {
            Console.WriteLine("SaveCoins CLI-Miner / Verifizierer");
            Console.WriteLine();
            Console.WriteLine("  SaveCoins.Miner.exe mine [Optionen]");
            Console.WriteLine("    --difficulty <n>   Anzahl führender Nullbits (1..64, Default 12)");
            Console.WriteLine("    --threads <n>      Anzahl Mining-Threads (Default: CPU-Kerne)");
            Console.WriteLine("    --message <text>   Coinbase-Daten (Default: Hello SHA-512 PoW)");
            Console.WriteLine("    --address <addr>   Zieladresse für den Reward (im Testnetz im Header gebunden)");
            Console.WriteLine("    --wallet <name>    Adresse aus Wallet übernehmen (Default: letztes Wallet)");
            Console.WriteLine("    --password <pw>    Passwort, falls das Wallet verschlüsselt ist");
            Console.WriteLine("    --max <n>          maximale Hashanzahl, 0 = unbegrenzt");
            Console.WriteLine("    --node <endpoint>  gefundenen Block an Node-RPC submitten (z.B. 127.0.0.1:9400)");
            Console.WriteLine("    --tor <proxy>      SOCKS5 für Node-Verbindung (Default bei .onion: 127.0.0.1:9050)");
            Console.WriteLine("    --loop             Dauerbetrieb: TIP neu holen und Kette weiterbauen");
            Console.WriteLine("    --blocks <n>       maximale Blockanzahl im Dauerbetrieb, 0 = unbegrenzt");
            Console.WriteLine("    --duration <s>     maximale Laufzeit im Dauerbetrieb, 0 = unbegrenzt");
            Console.WriteLine();
            Console.WriteLine("  SaveCoins.Miner.exe verify --header <hex> --hash <hex>");
            Console.WriteLine();
            Console.WriteLine("  SaveCoins.Miner.exe help");
        }

        private sealed class MiningState
        {
            public volatile bool Cancel;
            public volatile bool Found;
            public volatile int Best;
            public long Counter;
            public MineResult Result;
        }
    }
}

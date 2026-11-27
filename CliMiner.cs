using System;
using System.Diagnostics;
using System.Text;
using System.Threading;
using SaveCoins.Core;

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
                return Mine(args);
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

        private static long UnixSeconds()
        {
            return (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
        }

        private static int Mine(string[] args)
        {
            int difficulty;
            if (!int.TryParse(Arg(args, "--difficulty", "18"), out difficulty) ||
                difficulty < 1 || difficulty > 64)
            {
                Console.Error.WriteLine("Ungueltige Difficulty (1..64).");
                return 1;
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
            string address = Arg(args, "--address", "(nicht angegeben)");

            BlockHeader template = new BlockHeader();
            template.Version = 1;
            template.PreviousHash = Crypto.Sha512(Encoding.UTF8.GetBytes("genesis-prev-hash"));
            template.MerkleRoot = Crypto.Sha512(Encoding.UTF8.GetBytes(message));
            template.Timestamp = UnixSeconds();
            template.DifficultyBits = difficulty;

            Console.WriteLine("SaveCoins CLI-Miner");
            Console.WriteLine("Difficulty : " + difficulty + " (erwartet 2^" + difficulty +
                              " = " + Math.Pow(2, difficulty).ToString("N0") + " Versuche)");
            Console.WriteLine("Threads    : " + threads);
            Console.WriteLine("Nachricht  : " + message);
            Console.WriteLine("Reward-Ziel: " + address);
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
            Console.WriteLine("Header    : " +
                BitConverter.ToString(result.HeaderBytes).Replace("-", " "));
            Console.WriteLine("Reward    : 50 SVC an " + address +
                " (nur gueltig, wenn die Adresse zum Coinbase gehoert)");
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
            Console.WriteLine("    --difficulty <n>   Anzahl führender Nullbits (1..64, Default 18)");
            Console.WriteLine("    --threads <n>      Anzahl Mining-Threads (Default: CPU-Kerne)");
            Console.WriteLine("    --message <text>   Coinbase-Daten (Default: Hello SHA-512 PoW)");
            Console.WriteLine("    --address <addr>   Zieladresse für den Reward (nur Anzeige)");
            Console.WriteLine("    --max <n>          maximale Hashanzahl, 0 = unbegrenzt");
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

using System;
using System.Collections.Generic;
using System.Globalization;
using System.IO;
using System.Net.Sockets;
using System.Text;
using SaveCoins.Core;
using SaveCoins.WalletEngine;

namespace SaveCoins.WalletCli
{
    /// <summary>
    /// Schlanke CLI über der gemeinsamen Engine. Keine eigene Krypto- oder
    /// Ledger-Logik mehr: CLI und GUI nutzen exakt dieselben Funktionen.
    /// </summary>
    internal static class Program
    {
        private static int Main(string[] args)
        {
            try
            {
                Engine.EnsureDirectories();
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
                if (command == "credit")
                {
                    Console.Error.WriteLine(
                        "credit ist deaktiviert: lokale Geld-Simulation wurde entfernt.");
                    return 1;
                }
                if (command == "transfer") return Transfer(args);
                if (command == "sign") return Sign(args);
                if (command == "verify") return VerifySignature(args);
                if (command == "tx") return CreateTransaction(args);
                if (command == "broadcast") return BroadcastTransaction(args);
                if (command == "claim") return ClaimRewards(args);
                if (command == "sync") return SyncNode(args);
                if (command == "encrypt") return EncryptWallet(args);
                if (command == "decrypt") return DecryptWallet(args);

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
                if (string.Equals(args[i], flag, StringComparison.OrdinalIgnoreCase)) return true;
            }
            return false;
        }

        private static string Password(string[] args)
        {
            string value = Arg(args, "--password", "");
            return value.Length > 0 ? value : ReadPassword("Passwort: ");
        }

        private static string ReadPassword(string prompt)
        {
            Console.Write(prompt);
            StringBuilder text = new StringBuilder();
            while (true)
            {
                ConsoleKeyInfo key = Console.ReadKey(true);
                if (key.Key == ConsoleKey.Enter)
                {
                    Console.WriteLine();
                    return text.ToString();
                }
                if (key.Key == ConsoleKey.Backspace && text.Length > 0)
                {
                    text.Length--;
                    Console.Write("\b \b");
                }
                else if (!char.IsControl(key.KeyChar))
                {
                    text.Append(key.KeyChar);
                    Console.Write("*");
                }
            }
        }

        private static WalletConfig Config(string[] args)
        {
            WalletConfig config = Engine.LoadConfig();
            string node = Arg(args, "--node", "");
            if (node.Length > 0) config.Node = node;
            string tor = Arg(args, "--tor", "");
            if (tor.Length > 0) config.TorProxy = tor;
            return config;
        }

        private static WalletKey Key(string[] args, string fallback)
        {
            return Engine.LoadWallet(Arg(args, "--name", fallback), Arg(args, "--password", ""));
        }

        private static string ResolveAddress(string value, string password = "")
        {
            if (string.IsNullOrEmpty(value)) return "";
            if (value.StartsWith("S", StringComparison.Ordinal) && value.Length >= 20) return value;
            try { return Engine.LoadWallet(value, password).Address; }
            catch { return value; }
        }

        private static int NewWallet(string[] args)
        {
            string name = Arg(args, "--name", "wallet" + (Engine.ListWallets().Count + 1));
            WalletKey key = Engine.CreateWallet(name);
            Console.WriteLine("Wallet       : " + key.Name);
            Console.WriteLine("Adresse      : " + key.Address);
            Console.WriteLine("Signaturraum : " + Engine.LeavesFor(key.Height) +
                              " (Baumhoehe " + key.Height + ")");
            return 0;
        }

        private static int ListWallets()
        {
            foreach (string name in Engine.ListWallets())
            {
                Console.WriteLine(name + (Engine.IsEncrypted(name) ? "  [verschluesselt]" : ""));
            }
            return 0;
        }

        private static int ShowWallet(string[] args)
        {
            WalletKey key = Key(args, Engine.LoadConfig().LastWallet);
            Console.WriteLine("Name         : " + key.Name);
            Console.WriteLine("Adresse      : " + key.Address);
            Console.WriteLine("Baumhoehe    : " + key.Height);
            Console.WriteLine("Signaturraum : " + Engine.LeavesFor(key.Height));
            Console.WriteLine("Naechster Index: " + key.Index + " von " + Engine.LeavesFor(key.Height));
            Console.WriteLine("Root         : " + Crypto.ToHex(key.Root));
            if (HasFlag(args, "--private")) Console.WriteLine("Seed         : " + Crypto.ToHex(key.Seed));
            return 0;
        }

        private static int PrintAddress(string[] args)
        {
            Console.WriteLine(Key(args, Engine.LoadConfig().LastWallet).Address);
            return 0;
        }

        private static int PrintBalance(string[] args)
        {
            WalletKey key = Key(args, Engine.LoadConfig().LastWallet);
            int count;
            long balance = Engine.Balance(key.Address, out count);
            Console.WriteLine("Adresse : " + key.Address);
            Console.WriteLine("Guthaben: " + balance + " SVC (" + count + " UTXOs)");
            return 0;
        }

        private static double FeeRate(string[] args)
        {
            double rate;
            string fallback = Engine.LoadConfig().FeeRate.ToString(CultureInfo.InvariantCulture);
            if (!double.TryParse(Arg(args, "--fee-rate", fallback),
                    NumberStyles.Float, CultureInfo.InvariantCulture, out rate))
            {
                rate = Crypto.MinFeeRate;
            }
            return Crypto.ClampFeeRate(rate);
        }

        private static string FeeRecipient(string[] args, string senderAddress)
        {
            string given = Arg(args, "--fee-to", "");
            if (given.Length > 0) return ResolveAddress(given, Arg(args, "--password", ""));
            try
            {
                string coinbase = Engine.QueryTipCoinbase(Config(args));
                if (coinbase.Length > 0) return coinbase;
            }
            catch { }
            return senderAddress;
        }

        private static long Amount(string[] args)
        {
            long amount;
            if (!long.TryParse(Arg(args, "--amount", "0"), out amount) ||
                amount < Crypto.MinFeeAmount)
            {
                throw new ArgumentException("Betrag muss mindestens " +
                    Crypto.MinFeeAmount + " SVC betragen (Gebuehrenrundung).");
            }
            return amount;
        }

        private static int Transfer(string[] args)
        {
            WalletKey sender = Key(args, Engine.LoadConfig().LastWallet);
            string to = ResolveAddress(Arg(args, "--to", ""), Arg(args, "--password", ""));
            if (to.Length == 0) throw new ArgumentException("--to wird benötigt.");
            long amount = Amount(args);
            double rate = FeeRate(args);
            string feeTo = FeeRecipient(args, sender.Address);
            long fee = Crypto.CalculateFee(amount, rate);

            long sum = 0;
            List<Utxo> selected = new List<Utxo>();
            List<Utxo> mine = new List<Utxo>();
            foreach (Utxo utxo in Engine.LoadUtxos())
            {
                if (string.Equals(utxo.Address, sender.Address, StringComparison.Ordinal))
                {
                    mine.Add(utxo);
                }
            }
            mine.Sort(delegate(Utxo a, Utxo b) { return b.Amount.CompareTo(a.Amount); });
            foreach (Utxo utxo in mine)
            {
                selected.Add(utxo);
                sum += utxo.Amount;
                if (sum >= amount + fee) break;
            }
            if (sum < amount + fee)
            {
                throw new InvalidOperationException("Unzureichendes Guthaben: " + sum +
                    " SVC vorhanden, " + (amount + fee) + " SVC inkl. Gebuehr gewuenscht.");
            }

            long now = (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
            string txid = Crypto.ToHex(Crypto.Sha512(Encoding.UTF8.GetBytes(
                sender.Address + to + amount + fee + feeTo + now +
                Guid.NewGuid().ToString("N")))).Substring(0, 32);

            List<Utxo> utxos = Engine.LoadUtxos();
            HashSet<string> spent = new HashSet<string>(StringComparer.OrdinalIgnoreCase);
            foreach (Utxo utxo in selected) spent.Add(utxo.TxId);
            utxos.RemoveAll(delegate(Utxo utxo) { return spent.Contains(utxo.TxId); });

            Utxo payment = new Utxo();
            payment.TxId = txid + ":0";
            payment.Address = to;
            payment.Amount = amount;
            payment.Time = now;
            utxos.Add(payment);

            if (sum > amount + fee)
            {
                Utxo change = new Utxo();
                change.TxId = txid + ":1";
                change.Address = sender.Address;
                change.Amount = sum - amount - fee;
                change.Time = now;
                utxos.Add(change);
            }

            Utxo feeUtxo = new Utxo();
            feeUtxo.TxId = txid + ":2";
            feeUtxo.Address = feeTo;
            feeUtxo.Amount = fee;
            feeUtxo.Time = now;
            utxos.Add(feeUtxo);

            Engine.SaveUtxos(utxos);
            Engine.AppendHistory("TRANSFER", amount + " SVC " + sender.Address + " -> " + to +
                ", Gebuehr " + fee + " SVC an " + feeTo + " (" + txid + ")");

            Console.WriteLine("Ueberweisung  : " + amount + " SVC");
            Console.WriteLine("Von           : " + sender.Address);
            Console.WriteLine("An            : " + to);
            Console.WriteLine("Gebuehr       : " + fee + " SVC (" +
                (rate * 100).ToString("0.0", CultureInfo.InvariantCulture) + " %) an " + feeTo);
            Console.WriteLine("TXID          : " + txid);
            Console.WriteLine("Wechselgeld   : " + (sum - amount - fee) + " SVC");
            return 0;
        }

        private static int Sign(string[] args)
        {
            WalletKey key = Key(args, Engine.LoadConfig().LastWallet);
            string path = Engine.SignMessage(key, Arg(args, "--message", ""));
            Console.WriteLine("Signatur     : " + path);
            Console.WriteLine("Index        : " + key.Index);
            Console.WriteLine("Adresse      : " + key.Address);
            return 0;
        }

        private static int VerifySignature(string[] args)
        {
            string file = Arg(args, "--file", "");
            if (!File.Exists(file)) throw new FileNotFoundException(file);
            bool valid = Engine.VerifySignature(file, Arg(args, "--message", ""));
            Console.WriteLine("Post-Quantum Signatur gueltig: " + valid);
            return valid ? 0 : 1;
        }

        private static int CreateTransaction(string[] args)
        {
            WalletKey sender = Key(args, Engine.LoadConfig().LastWallet);
            string recipient = ResolveAddress(Arg(args, "--to", ""), Arg(args, "--password", ""));
            if (recipient.Length == 0) throw new ArgumentException("--to wird benötigt.");
            long amount = Amount(args);
            TransactionDraft draft = Engine.CreateTransaction(sender, recipient, amount,
                FeeRate(args), FeeRecipient(args, sender.Address));

            Console.WriteLine("Transaktion erstellt : " + draft.TxId);
            Console.WriteLine("Betrag               : " + amount + " SVC an " + recipient);
            Console.WriteLine("Gebuehr              : " + draft.Fee + " SVC an " + draft.FeeTo);
            Console.WriteLine("Wechselgeld          : " + draft.Change + " SVC");
            Console.WriteLine("Datei                : " + draft.FilePath);
            Console.WriteLine("Signatur-Index       : " + draft.SignatureIndex);
            Console.WriteLine("Verifikation         : verify --file \"" + draft.FilePath +
                              "\" --message \"" + draft.Canonical + "\"");
            return 0;
        }

        private static int BroadcastTransaction(string[] args)
        {
            string file = Arg(args, "--file", "");
            if (file.Length == 0)
            {
                DirectoryInfo dir = new DirectoryInfo(Path.Combine(Engine.Directory, "transactions"));
                FileInfo newest = null;
                foreach (FileInfo candidate in dir.GetFiles("*.tx"))
                {
                    if (newest == null || candidate.LastWriteTime > newest.LastWriteTime) newest = candidate;
                }
                if (newest == null) throw new FileNotFoundException("Keine .tx-Datei gefunden.");
                file = newest.FullName;
            }
            string answer = Engine.Broadcast(file, Config(args));
            Console.WriteLine("Node-Antwort: " + answer);
            if (answer != null && answer.StartsWith("OK|", StringComparison.Ordinal))
            {
                bool applied = Engine.ApplyTransaction(file, Config(args));
                Console.WriteLine("Lokales Ledger aktualisiert: " + applied);
                return 0;
            }
            return 1;
        }

        private static int ClaimRewards(string[] args)
        {
            WalletKey key = Key(args, Engine.LoadConfig().LastWallet);
            long total;
            int rejected;
            int claimed = Engine.ClaimRewards(Config(args), key.Address, out total, out rejected);
            Console.WriteLine("Eingeloest: " + claimed + " Bloecke (" + total + " SVC), " +
                              "abgelehnt: " + rejected);
            return 0;
        }

        private static int SyncNode(string[] args)
        {
            NodeStatus status = Engine.QueryNode(Config(args));
            Console.WriteLine("Node    : " + status.Tip);
            Console.WriteLine("Hoehe   : " + status.Height);
            Console.WriteLine("Peers   : " + status.Peers);
            Console.WriteLine("Mempool : " + status.Mempool);

            if (HasFlag(args, "--chain") || HasFlag(args, "--mempool"))
            {
                WalletConfig config = Config(args);
                using (TcpClient client = Engine.Connect(config.Node, config.TorProxy, config.UseTor))
                using (NetworkStream stream = client.GetStream())
                using (StreamWriter writer = new StreamWriter(stream, new UTF8Encoding(false)))
                using (StreamReader reader = new StreamReader(stream, new UTF8Encoding(false)))
                {
                    writer.AutoFlush = true;
                    if (HasFlag(args, "--chain")) writer.WriteLine("CHAIN");
                    string line;
                    while ((line = reader.ReadLine()) != null && line != "END")
                    {
                        Console.WriteLine(line);
                    }
                    if (HasFlag(args, "--mempool")) writer.WriteLine("MEMPOOL");
                    if (HasFlag(args, "--mempool"))
                    {
                        while ((line = reader.ReadLine()) != null && line != "END")
                        {
                            Console.WriteLine(line);
                        }
                    }
                }
            }
            return 0;
        }

        private static int EncryptWallet(string[] args)
        {
            string name = Arg(args, "--name", Engine.LoadConfig().LastWallet);
            Engine.EncryptWallet(name, Password(args));
            Console.WriteLine("Wallet verschlüsselt: " + name);
            return 0;
        }

        private static int DecryptWallet(string[] args)
        {
            string name = Arg(args, "--name", Engine.LoadConfig().LastWallet);
            Engine.DecryptWallet(name, Password(args));
            Console.WriteLine("Wallet entschlüsselt: " + name);
            return 0;
        }

        private static void PrintHelp()
        {
            Console.WriteLine("SaveCoins Post-Quantum Wallet CLI");
            Console.WriteLine("Verfahren: Lamport-OTS im SHA-512-Merkle-Baum (neu 4096 Signaturen, alte Wallets behalten ihre Hoehe)");
            Console.WriteLine("Gemeinsame Engine mit der GUI: identisches Ledger, identische Chain.");
            Console.WriteLine();
            Console.WriteLine("  SaveCoins.Wallet.exe new --name <name>");
            Console.WriteLine("  SaveCoins.Wallet.exe list");
            Console.WriteLine("  SaveCoins.Wallet.exe show --name <name> [--private] [--password <pw>]");
            Console.WriteLine("  SaveCoins.Wallet.exe address --name <name>");
            Console.WriteLine("  SaveCoins.Wallet.exe balance --name <name>");
            Console.WriteLine("  (credit entfernt - lokale Geld-Simulation ist deaktiviert)");
            Console.WriteLine("  SaveCoins.Wallet.exe transfer --from <name> --to <name|addr> --amount <n> [--fee-rate 0.01..0.02] [--fee-to <addr>]");
            Console.WriteLine("  SaveCoins.Wallet.exe sign --name <name> --message <text>");
            Console.WriteLine("  SaveCoins.Wallet.exe verify --file <sig> --message <text>");
            Console.WriteLine("  SaveCoins.Wallet.exe tx --from <name> --to <name|addr> --amount <n> [--fee-rate 0.01..0.02] [--fee-to <addr>]");
            Console.WriteLine("  SaveCoins.Wallet.exe broadcast [--file <tx>] [--node <rpc>]");
            Console.WriteLine("  SaveCoins.Wallet.exe claim --name <name> [--node <rpc>]");
            Console.WriteLine("  SaveCoins.Wallet.exe sync [--chain] [--mempool] [--node <rpc>]");
            Console.WriteLine("  SaveCoins.Wallet.exe encrypt --name <name> [--password <pw>]");
            Console.WriteLine("  SaveCoins.Wallet.exe decrypt --name <name> [--password <pw>]");
            Console.WriteLine();
            Console.WriteLine("Mindestbetrag wegen 1-2 % Gebuehr: " + Crypto.MinFeeAmount + " SVC.");
            Console.WriteLine("Tor: --tor 127.0.0.1:9050 oder Einstellung in wallet.config.");
        }
    }
}

using System;
using System.Diagnostics;
using System.IO;
using System.Net.Sockets;
using System.Security.Cryptography;
using System.Text;

namespace SaveCoins.Core
{
    /// <summary>
    /// Blockheader von SaveCoins: 152 Byte.
    /// version(4) | prevHash(64) | merkleRoot(64) | timestamp(8) | difficulty(4) | nonce(8)
    /// </summary>
    public sealed class BlockHeader
    {
        public int Version;
        public byte[] PreviousHash;
        public byte[] MerkleRoot;
        public long Timestamp;
        public int DifficultyBits;
        public ulong Nonce;

        public BlockHeader()
        {
            PreviousHash = new byte[64];
            MerkleRoot = new byte[64];
            Version = 1;
        }

        public byte[] ToBytes()
        {
            byte[] result = new byte[152];
            Buffer.BlockCopy(BitConverter.GetBytes(Version), 0, result, 0, 4);
            Buffer.BlockCopy(PreviousHash, 0, result, 4, 64);
            Buffer.BlockCopy(MerkleRoot, 0, result, 68, 64);
            Buffer.BlockCopy(BitConverter.GetBytes(Timestamp), 0, result, 132, 8);
            Buffer.BlockCopy(BitConverter.GetBytes(DifficultyBits), 0, result, 140, 4);

            ulong n = Nonce;
            for (int i = 0; i < 8; i++)
            {
                result[144 + i] = (byte)(n & 0xFF);
                n >>= 8;
            }
            return result;
        }

        public static BlockHeader FromBytes(byte[] bytes)
        {
            if (bytes == null || bytes.Length != 152)
            {
                throw new ArgumentException("Ein Blockheader muss genau 152 Byte lang sein.");
            }

            BlockHeader header = new BlockHeader();
            header.Version = BitConverter.ToInt32(bytes, 0);
            header.PreviousHash = Copy(bytes, 4, 64);
            header.MerkleRoot = Copy(bytes, 68, 64);
            header.Timestamp = BitConverter.ToInt64(bytes, 132);
            header.DifficultyBits = BitConverter.ToInt32(bytes, 140);
            header.Nonce = 0;
            for (int i = 7; i >= 0; i--)
            {
                header.Nonce = (header.Nonce << 8) | bytes[144 + i];
            }
            return header;
        }

        public static BlockHeader Clone(BlockHeader source)
        {
            BlockHeader header = new BlockHeader();
            header.Version = source.Version;
            header.PreviousHash = (byte[])source.PreviousHash.Clone();
            header.MerkleRoot = (byte[])source.MerkleRoot.Clone();
            header.Timestamp = source.Timestamp;
            header.DifficultyBits = source.DifficultyBits;
            header.Nonce = source.Nonce;
            return header;
        }

        private static byte[] Copy(byte[] source, int offset, int length)
        {
            byte[] result = new byte[length];
            Buffer.BlockCopy(source, offset, result, 0, length);
            return result;
        }
    }

    public static class Crypto
    {
        private const string Base58Alphabet =
            "123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

        [ThreadStatic]
        private static SHA512 _oneShotSha;

        /// <summary>
        /// Wiederverwendete Instanz: ComputeHash setzt den Zustand nach jedem
        /// Aufruf zurück. Wichtig für den 4096-Blatt-Merkle-Baum, der mehrere
        /// Millionen Hashes braucht.
        /// </summary>
        public static byte[] Sha512(byte[] data)
        {
            SHA512 sha = _oneShotSha;
            if (sha == null)
            {
                sha = SHA512.Create();
                _oneShotSha = sha;
            }
            return sha.ComputeHash(data);
        }

        /// <summary>
        /// Präfix für die Coinbase-Verpflichtung. Der MerkleRoot eines
        /// Testnetz-Blocks ist SHA512(CoinbasePrefix + Empfängeradresse), womit
        /// die Reward-Adresse kryptografisch im Header gebunden ist.
        /// </summary>
        public const string CoinbasePrefix = "svc-testnet-coinbase:";

        /// <summary>
        /// Gebührenrahmen des Prototyps: 1-2 % des gesendeten Betrags.
        /// Der Betrag wird kaufmännisch auf ganze SVC aufgerundet.
        /// </summary>
        public const double MinFeeRate = 0.01;
        public const double MaxFeeRate = 0.02;

        /// <summary>
        /// Das Demo-Ledger rechnet in ganzen SVC. Erst ab 100 SVC lässt sich
        /// eine Gebühr von 1-2 % ohne Rundungsverzerrung erheben.
        /// </summary>
        public const long MinFeeAmount = 100;

        /// <summary>
        /// Difficulty wird alle 10 Bloecke an die gemessene Blockzeit angepasst.
        /// Ziel: 60 Sekunden pro Block. Pro Epoche maximal Faktor 2 nach oben
        /// oder unten, damit einzelne Ausreisser die Kette nicht destabilisieren.
        /// </summary>
        public const int DifficultyWindow = 10;
        public const long TargetBlockSeconds = 60;
        public const int InitialDifficulty = 12;
        public const int MinDifficultyBits = 8;
        public const int MaxDifficultyBits = 32;

        public static int NextDifficulty(int previous, long elapsedSeconds, int intervals)
        {
            if (intervals <= 0) intervals = 1;
            if (previous < MinDifficultyBits) previous = MinDifficultyBits;
            if (previous > MaxDifficultyBits) previous = MaxDifficultyBits;

            long target = intervals * TargetBlockSeconds;
            if (elapsedSeconds <= 0) elapsedSeconds = 1;

            double ratio = (double)target / (double)elapsedSeconds;
            if (ratio < 0.5) ratio = 0.5;
            if (ratio > 2.0) ratio = 2.0;

            int next = (int)Math.Round(previous * ratio, MidpointRounding.AwayFromZero);
            if (next < MinDifficultyBits) next = MinDifficultyBits;
            if (next > MaxDifficultyBits) next = MaxDifficultyBits;
            return next;
        }

        public static double ClampFeeRate(double rate)
        {
            if (rate < MinFeeRate) return MinFeeRate;
            if (rate > MaxFeeRate) return MaxFeeRate;
            return rate;
        }

        public static long CalculateFee(long amount, double rate)
        {
            if (amount <= 0) return 0;
            long minFee = (long)Math.Ceiling(amount * MinFeeRate);
            long maxFee = (long)Math.Floor(amount * MaxFeeRate);
            if (maxFee < minFee) maxFee = minFee;

            long fee = (long)Math.Round(amount * ClampFeeRate(rate),
                MidpointRounding.AwayFromZero);
            if (fee < minFee) fee = minFee;
            if (fee > maxFee) fee = maxFee;
            return fee;
        }

        public static byte[] CoinbaseRoot(string address)
        {
            return Sha512(Encoding.UTF8.GetBytes(CoinbasePrefix + address));
        }

        public static byte[] DoubleSha512(byte[] data)
        {
            using (SHA512 sha = SHA512.Create())
            {
                byte[] first = sha.ComputeHash(data);
                return sha.ComputeHash(first);
            }
        }

        /// <summary>
        /// Anzahl der führenden Nullbits. Ein Treffer bei Difficulty n hat
        /// die Wahrscheinlichkeit 2^-n (im Mittel also 2^n Versuche).
        /// </summary>
        public static int CountLeadingZeroBits(byte[] hash)
        {
            int count = 0;
            for (int i = 0; i < hash.Length; i++)
            {
                if (hash[i] == 0)
                {
                    count += 8;
                    continue;
                }
                int value = hash[i];
                while ((value & 0x80) == 0)
                {
                    count++;
                    value <<= 1;
                }
                return count;
            }
            return count;
        }

        public static string ToHex(byte[] bytes)
        {
            return BitConverter.ToString(bytes).Replace("-", "");
        }

        public static byte[] FromHex(string hex)
        {
            if (hex == null)
            {
                throw new ArgumentNullException("hex");
            }

            StringBuilder clean = new StringBuilder();
            for (int i = 0; i < hex.Length; i++)
            {
                if (!char.IsWhiteSpace(hex[i]))
                {
                    clean.Append(hex[i]);
                }
            }

            string text = clean.ToString();
            if (text.Length % 2 != 0)
            {
                throw new ArgumentException("Hex-String hat ungerade Länge.");
            }

            byte[] result = new byte[text.Length / 2];
            for (int i = 0; i < result.Length; i++)
            {
                result[i] = Convert.ToByte(text.Substring(i * 2, 2), 16);
            }
            return result;
        }

        public static string Base58Encode(byte[] input)
        {
            if (input == null || input.Length == 0)
            {
                return "";
            }

            int[] digits = new int[input.Length * 138 / 100 + 1];
            int length = 1;
            for (int i = 0; i < input.Length; i++)
            {
                int carry = input[i];
                for (int j = 0; j < length; j++)
                {
                    carry += digits[j] * 256;
                    digits[j] = carry % 58;
                    carry /= 58;
                }
                while (carry > 0)
                {
                    digits[length++] = carry % 58;
                    carry /= 58;
                }
            }

            int leadingZeroes = 0;
            while (leadingZeroes < input.Length && input[leadingZeroes] == 0)
            {
                leadingZeroes++;
            }

            char[] result = new char[leadingZeroes + length];
            for (int i = 0; i < leadingZeroes; i++)
            {
                result[i] = '1';
            }
            for (int i = 0; i < length; i++)
            {
                result[leadingZeroes + i] = Base58Alphabet[digits[length - 1 - i]];
            }
            return new string(result);
        }

        /// <summary>
        /// Base58Check mit Double-SHA-512-Prüfsumme (4 Byte) statt Double-SHA-256.
        /// </summary>
        public static string Base58Check(byte version, byte[] payload)
        {
            byte[] data = new byte[payload.Length + 1];
            data[0] = version;
            Buffer.BlockCopy(payload, 0, data, 1, payload.Length);

            byte[] checksumFull = DoubleSha512(data);
            byte[] result = new byte[data.Length + 4];
            Buffer.BlockCopy(data, 0, result, 0, data.Length);
            Buffer.BlockCopy(checksumFull, 0, result, data.Length, 4);
            return Base58Encode(result);
        }

        /// <summary>
        /// SaveCoins-Adresse: "S" + Base58Check(0x00, SHA512(Qx||Qy)[0..19]).
        /// </summary>
        public static string AddressFromPublicKey(byte[] qx, byte[] qy)
        {
            byte[] publicKey = new byte[qx.Length + qy.Length];
            Buffer.BlockCopy(qx, 0, publicKey, 0, qx.Length);
            Buffer.BlockCopy(qy, 0, publicKey, qx.Length, qy.Length);

            byte[] hashed = Sha512(publicKey);
            byte[] payload = new byte[20];
            Buffer.BlockCopy(hashed, 0, payload, 0, 20);
            return "S" + Base58Check(0x00, payload);
        }
    }

    /// <summary>
    /// Wiederverwendbarer Hasher pro Thread: ein vorallokierter Header-Puffer
    /// und eine SHA512-Instanz. ComputeHash setzt den Zustand nach jedem Aufruf zurück.
    /// </summary>
    public sealed class HashEngine : IDisposable
    {
        private const int NonceOffset = 144;
        private readonly byte[] _header;
        private readonly SHA512 _sha;

        public HashEngine(BlockHeader template)
        {
            _header = template.ToBytes();
            _sha = SHA512.Create();
        }

        public byte[] Hash(ulong nonce)
        {
            ulong n = nonce;
            for (int i = 0; i < 8; i++)
            {
                _header[NonceOffset + i] = (byte)(n & 0xFF);
                n >>= 8;
            }
            byte[] first = _sha.ComputeHash(_header);
            return _sha.ComputeHash(first);
        }

        public void Dispose()
        {
            _sha.Dispose();
        }
    }

    public sealed class MineProgress
    {
        public ulong Nonce;
        public long Hashes;
        public int Best;
        public double HashRate;
        public double ElapsedMs;
    }

    public sealed class MineResult
    {
        public ulong Nonce;
        public byte[] Hash;
        public byte[] HeaderBytes;
        public int LeadingZeros;
        public long Hashes;
        public double ElapsedMs;
    }

    public static class Miner
    {
        /// <summary>
        /// Einzelthread-Miner für UI und Tests. Liefert null bei Abbruch.
        /// </summary>
        public static MineResult Mine(
            BlockHeader template,
            int difficulty,
            Func<bool> cancel,
            Action<MineProgress> report,
            ulong startNonce = 0,
            ulong nonceStep = 1)
        {
            BlockHeader header = BlockHeader.Clone(template);
            header.Nonce = startNonce;

            if (nonceStep < 1) nonceStep = 1;

            using (HashEngine engine = new HashEngine(header))
            {
                Stopwatch stopwatch = Stopwatch.StartNew();
                ulong nonce = startNonce;
                long hashes = 0;
                int best = -1;

                while (true)
                {
                    if (cancel != null && cancel())
                    {
                        return null;
                    }

                    byte[] hash = engine.Hash(nonce);
                    int zeros = Crypto.CountLeadingZeroBits(hash);
                    if (zeros > best)
                    {
                        best = zeros;
                    }
                    hashes++;

                    if (zeros >= difficulty)
                    {
                        header.Nonce = nonce;
                        MineResult result = new MineResult();
                        result.Nonce = nonce;
                        result.Hash = hash;
                        result.HeaderBytes = header.ToBytes();
                        result.LeadingZeros = zeros;
                        result.Hashes = hashes;
                        result.ElapsedMs = stopwatch.Elapsed.TotalMilliseconds;
                        return result;
                    }

                    nonce += nonceStep;

                    if (report != null && (hashes & 2047) == 0)
                    {
                        MineProgress progress = new MineProgress();
                        progress.Nonce = nonce;
                        progress.Hashes = hashes;
                        progress.Best = best;
                        progress.HashRate = hashes /
                            Math.Max(0.001, stopwatch.Elapsed.TotalSeconds);
                        progress.ElapsedMs = stopwatch.Elapsed.TotalMilliseconds;
                        report(progress);
                    }
                }
            }
        }
    }

    /// <summary>
    /// Minimaler SOCKS5-Client (No-Auth). Damit können Node und Wallet ihre
    /// Verbindungen über einen lokalen Tor-Daemon (SOCKS5, meist Port 9050)
    /// zu .onion-Hidden-Services aufbauen.
    /// </summary>
    public static class Socks5
    {
        public static TcpClient Connect(string targetHost, int targetPort,
            string proxyHost, int proxyPort)
        {
            if (string.IsNullOrEmpty(targetHost))
            {
                throw new ArgumentException("targetHost");
            }
            if (targetPort < 1 || targetPort > 65535)
            {
                throw new ArgumentException("targetPort");
            }
            if (string.IsNullOrEmpty(proxyHost))
            {
                proxyHost = "127.0.0.1";
            }
            if (proxyPort < 1 || proxyPort > 65535)
            {
                proxyPort = 9050;
            }

            TcpClient client = new TcpClient();
            try
            {
                client.Connect(proxyHost, proxyPort);
                NetworkStream stream = client.GetStream();

                stream.WriteByte(0x05);
                stream.WriteByte(0x01);
                stream.WriteByte(0x00);

                byte[] method = new byte[2];
                ReadExact(stream, method, 2);
                if (method[0] != 0x05 || method[1] != 0x00)
                {
                    throw new IOException("SOCKS5-Authentifizierung wird vom Proxy nicht unterstützt.");
                }

                byte[] hostBytes = Encoding.ASCII.GetBytes(targetHost);
                if (hostBytes.Length > 255)
                {
                    throw new ArgumentException("Zielhost ist zu lang für SOCKS5.");
                }

                byte[] request = new byte[5 + hostBytes.Length + 2];
                request[0] = 0x05;
                request[1] = 0x01;
                request[2] = 0x00;
                request[3] = 0x03; // Domainname (funktioniert auch für .onion)
                request[4] = (byte)hostBytes.Length;
                Buffer.BlockCopy(hostBytes, 0, request, 5, hostBytes.Length);
                int portOffset = 5 + hostBytes.Length;
                request[portOffset] = (byte)(targetPort >> 8);
                request[portOffset + 1] = (byte)(targetPort & 0xFF);
                stream.Write(request, 0, request.Length);

                byte[] header = new byte[4];
                ReadExact(stream, header, 4);
                if (header[0] != 0x05 || header[1] != 0x00)
                {
                    throw new IOException("SOCKS5 CONNECT fehlgeschlagen (Code " + header[1] + ").");
                }

                if (header[3] == 0x01)
                {
                    ReadExact(stream, new byte[6], 6);
                }
                else if (header[3] == 0x03)
                {
                    byte[] length = new byte[1];
                    ReadExact(stream, length, 1);
                    ReadExact(stream, new byte[length[0] + 2], length[0] + 2);
                }
                else if (header[3] == 0x04)
                {
                    ReadExact(stream, new byte[18], 18);
                }
                else
                {
                    throw new IOException("Unbekannter SOCKS5-Adresstyp " + header[3] + ".");
                }

                return client;
            }
            catch
            {
                try { client.Close(); } catch { }
                throw;
            }
        }

        private static void ReadExact(Stream stream, byte[] buffer, int count)
        {
            int total = 0;
            while (total < count)
            {
                int read = stream.Read(buffer, total, count - total);
                if (read <= 0)
                {
                    throw new EndOfStreamException("SOCKS5-Verbindung wurde unerwartet geschlossen.");
                }
                total += read;
            }
        }
    }
}

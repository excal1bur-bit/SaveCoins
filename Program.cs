using System;
using System.ComponentModel;
using System.Drawing;
using System.Text;
using System.Windows.Forms;
using SaveCoins.Core;

namespace SaveCoins.Gui
{
    internal static class Program
    {
        [STAThread]
        private static void Main()
        {
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            Application.Run(new MinerForm());
        }
    }

    internal sealed class MinerForm : Form
    {
        private readonly BackgroundWorker _worker;

        private NumericUpDown _difficulty;
        private TextBox _message;
        private Button _startButton;
        private Label _status;
        private Label _nonce;
        private TextBox _hash;
        private Label _zeros;
        private Label _stats;
        private Label _expected;
        private TextBox _log;

        public MinerForm()
        {
            Text = "SaveCoins (SVC) – SHA-512 PoW Miner";
            StartPosition = FormStartPosition.CenterScreen;
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = false;
            ClientSize = new Size(620, 482);

            AddLabel("Difficulty (führende Nullbits):", 20, 16, 230);

            _difficulty = new NumericUpDown();
            _difficulty.Location = new Point(260, 12);
            _difficulty.Size = new Size(70, 25);
            _difficulty.Minimum = 1;
            _difficulty.Maximum = 32;
            _difficulty.Value = 18;
            Controls.Add(_difficulty);

            _expected = AddLabel("", 345, 16, 255);
            UpdateExpected();
            _difficulty.ValueChanged += (sender, e) => UpdateExpected();

            AddLabel("Nachricht / Coinbase-Daten:", 20, 50, 230);

            _message = new TextBox();
            _message.Location = new Point(260, 46);
            _message.Size = new Size(335, 25);
            _message.Text = "Hello SHA-512 PoW";
            Controls.Add(_message);

            _startButton = new Button();
            _startButton.Text = "Mining starten";
            _startButton.Location = new Point(20, 84);
            _startButton.Size = new Size(140, 32);
            Controls.Add(_startButton);
            _startButton.Click += StartButtonClick;

            _status = AddLabel("Bereit.", 20, 126, 580);
            _nonce = AddLabel("Nonce: -", 20, 150, 580);

            _hash = new TextBox();
            _hash.Location = new Point(20, 174);
            _hash.Size = new Size(580, 42);
            _hash.Multiline = true;
            _hash.ReadOnly = true;
            _hash.WordWrap = true;
            _hash.Font = new Font("Consolas", 9F);
            Controls.Add(_hash);

            _zeros = AddLabel("Führende Nullbits: -", 20, 224, 580);
            _stats = AddLabel("Hashes: 0 | Rate: 0 H/s | Zeit: 0 ms", 20, 248, 580);

            _log = new TextBox();
            _log.Location = new Point(20, 278);
            _log.Size = new Size(580, 180);
            _log.Multiline = true;
            _log.ReadOnly = true;
            _log.WordWrap = true;
            _log.ScrollBars = ScrollBars.Vertical;
            _log.Font = new Font("Consolas", 9F);
            Controls.Add(_log);
            Log("SaveCoins-Miner bereit. Difficulty 18 entspricht etwa 262.000 Versuchen.");

            _worker = new BackgroundWorker();
            _worker.WorkerReportsProgress = true;
            _worker.WorkerSupportsCancellation = true;
            _worker.DoWork += MiningDoWork;
            _worker.ProgressChanged += MiningProgressChanged;
            _worker.RunWorkerCompleted += MiningCompleted;
        }

        private Label AddLabel(string text, int x, int y, int width)
        {
            Label label = new Label();
            label.Text = text;
            label.Location = new Point(x, y);
            label.Size = new Size(width, 22);
            Controls.Add(label);
            return label;
        }

        private void UpdateExpected()
        {
            int difficulty = (int)_difficulty.Value;
            _expected.Text = "Erwartete Versuche ca. 2^" + difficulty +
                             " = " + Math.Pow(2, difficulty).ToString("N0");
        }

        private void Log(string line)
        {
            _log.AppendText("[" + DateTime.Now.ToString("HH:mm:ss") + "] " +
                            line + Environment.NewLine);
        }

        private void StartButtonClick(object sender, EventArgs e)
        {
            if (_worker.IsBusy)
            {
                _worker.CancelAsync();
                _startButton.Enabled = false;
                _startButton.Text = "Breche ab...";
                _status.Text = "Abbruch wird angefordert ...";
                return;
            }

            WorkInput input = new WorkInput();
            input.Difficulty = (int)_difficulty.Value;
            input.Message = _message.Text;
            input.Template = new BlockHeader();
            input.Template.Version = 1;
            input.Template.PreviousHash = Crypto.Sha512(
                Encoding.UTF8.GetBytes("genesis-prev-hash"));
            input.Template.MerkleRoot = Crypto.Sha512(Encoding.UTF8.GetBytes(input.Message));
            input.Template.Timestamp = (long)(DateTime.UtcNow -
                new DateTime(1970, 1, 1, 0, 0, 0, DateTimeKind.Utc)).TotalSeconds;
            input.Template.DifficultyBits = input.Difficulty;

            _log.Clear();
            Log("Starte Mining: Difficulty=" + input.Difficulty +
                ", Nachricht=\"" + input.Message + "\"");
            _status.Text = "Mining läuft ...";
            _startButton.Text = "Stopp";
            _difficulty.Enabled = false;
            _message.Enabled = false;

            _worker.RunWorkerAsync(input);
        }

        private void MiningDoWork(object sender, DoWorkEventArgs e)
        {
            BackgroundWorker worker = (BackgroundWorker)sender;
            WorkInput input = (WorkInput)e.Argument;

            e.Result = Miner.Mine(
                input.Template,
                input.Difficulty,
                delegate { return worker.CancellationPending; },
                delegate(MineProgress progress) { worker.ReportProgress(0, progress); });
        }

        private void MiningProgressChanged(object sender, ProgressChangedEventArgs e)
        {
            MineProgress progress = (MineProgress)e.UserState;
            _nonce.Text = "Nonce: " + progress.Nonce;
            _zeros.Text = "Führende Nullbits (bisheriger Rekord): " + progress.Best;
            _stats.Text = "Hashes: " + progress.Hashes.ToString("N0") +
                          " | Rate: " + progress.HashRate.ToString("N0") +
                          " H/s | Zeit: " + progress.ElapsedMs.ToString("N0") + " ms";
        }

        private void MiningCompleted(object sender, RunWorkerCompletedEventArgs e)
        {
            _difficulty.Enabled = true;
            _message.Enabled = true;
            _startButton.Enabled = true;

            if (e.Error != null)
            {
                _status.Text = "Fehler: " + e.Error.Message;
                Log("FEHLER: " + e.Error);
                return;
            }

            MineResult result = e.Result as MineResult;
            if (result == null)
            {
                _status.Text = "Abgebrochen.";
                _startButton.Text = "Mining starten";
                Log("Mining abgebrochen.");
                return;
            }

            double seconds = Math.Max(0.001, result.ElapsedMs / 1000.0);

            _status.Text = "Block gefunden!";
            _startButton.Text = "Erneut minen";
            _nonce.Text = "Nonce: " + result.Nonce;
            _hash.Text = Crypto.ToHex(result.Hash);
            _zeros.Text = "Führende Nullbits: " + result.LeadingZeros +
                          " (Ziel: " + _difficulty.Value + ")";
            _stats.Text = "Hashes: " + result.Hashes.ToString("N0") +
                          " | Ø " + (result.Hashes / seconds).ToString("N0") +
                          " H/s | Zeit: " + result.ElapsedMs.ToString("N0") + " ms";

            Log("BLOCK GEFUNDEN!");
            Log("Nonce        : " + result.Nonce);
            Log("Hash         : " + Crypto.ToHex(result.Hash));
            Log("Nullbits     : " + result.LeadingZeros);
            Log("Hashes       : " + result.Hashes.ToString("N0"));
            Log("Header (hex) : " + BitConverter.ToString(result.HeaderBytes).Replace("-", " "));
        }

        private sealed class WorkInput
        {
            public int Difficulty;
            public string Message;
            public BlockHeader Template;
        }
    }
}
